import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import {
  BLUR_DEBOUNCE_MS,
  HOST_NAME_DEV,
  HOST_NAME_RELEASE,
  HOST_NAME_STORAGE_KEY,
  INSTANCE_ID_STORAGE_KEY,
  MAX_UPLOADED_ICON_CACHE,
  RECONNECT_BACKOFF_MS,
  TAB_QUERY_TIMEOUT_MS,
  WINDOW_NONE_COALESCE_MS,
  createBackgroundController,
  resolveHostName,
  resolveHostNameCandidates,
} from "../background-core.js";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const EXT_DIR = path.resolve(TEST_DIR, "..");

function flushMicrotasks(rounds = 8) {
  let chain = Promise.resolve();
  for (let index = 0; index < rounds; index += 1) {
    chain = chain.then(() => Promise.resolve());
  }
  return chain;
}

function createFakeClock() {
  let nowMs = 1766565000000;
  let nextId = 1;
  const timers = new Map();
  return {
    now: () => nowMs,
    setTimeout(fn, delay) {
      const id = nextId++;
      timers.set(id, { id, fn, runAt: nowMs + delay });
      return id;
    },
    clearTimeout(id) {
      timers.delete(id);
    },
    async advanceBy(ms) {
      const target = nowMs + ms;
      await flushMicrotasks(8);
      while (true) {
        let earliest = null;
        for (const item of timers.values()) {
          if (item.runAt <= target && (!earliest || item.runAt < earliest.runAt)) {
            earliest = item;
          }
        }
        if (!earliest) {
          break;
        }
        nowMs = earliest.runAt;
        timers.delete(earliest.id);
        earliest.fn();
        await flushMicrotasks(8);
      }
      nowMs = target;
      await flushMicrotasks(8);
    },
    pendingDelays: () => [...timers.values()].map((item) => item.runAt - nowMs),
  };
}

function createEventEmitter() {
  const listeners = new Set();
  return {
    addListener: (fn) => listeners.add(fn),
    removeListener: (fn) => listeners.delete(fn),
    emit: (...args) => {
      const results = [];
      for (const fn of [...listeners]) {
        results.push(fn(...args));
      }
      return results;
    },
  };
}

function createMockApi({
  windows = [],
  tabs = [],
  manifest = { update_url: "https://clients2.google.com/service/update2/crx" },
  storageData = {},
  sendMessageHandler,
  connectNativeHandler,
} = {}) {
  const windowMap = new Map(windows.map((win) => [win.id, { ...win }]));
  const tabMap = new Map(tabs.map((tab) => [tab.id, { ...tab }]));
  const storage = { ...storageData };
  const sentFrames = [];
  const ports = [];
  const warnings = [];

  const runtime = {
    lastError: null,
    getManifest: () => manifest,
    getURL: (path = "") => `chrome-extension://ext-id/${path}`,
    onMessage: createEventEmitter(),
    connectNative(hostName) {
      const port = {
        name: hostName,
        error: null,
        sent: [],
        onDisconnect: createEventEmitter(),
        onMessage: createEventEmitter(),
        postMessage(msg) {
          this.sent.push(msg);
          sentFrames.push(msg);
        },
        disconnect() {
          this.disconnected = true;
        },
        triggerDisconnect(errorMessage) {
          runtime.lastError = errorMessage ? { message: errorMessage } : null;
          this.error = errorMessage ? { message: errorMessage } : null;
          this.onDisconnect.emit(this);
          runtime.lastError = null;
        },
        triggerMessage(message) {
          this.onMessage.emit(message);
        },
      };
      if (connectNativeHandler) {
        connectNativeHandler(hostName, port);
      }
      ports.push(port);
      return port;
    },
  };

  const api = {
    runtime,
    storage: {
      local: {
        get: async (keys) => {
          const out = {};
          for (const key of Array.isArray(keys) ? keys : [keys]) {
            if (key in storage) {
              out[key] = storage[key];
            }
          }
          return out;
        },
        set: async (items) => {
          Object.assign(storage, items);
        },
      },
    },
    windows: {
      WINDOW_ID_NONE: -1,
      get: async (windowId) => {
        const found = windowMap.get(windowId);
        if (!found) {
          throw new Error(`No window with id: ${windowId}`);
        }
        return { ...found };
      },
      getAll: async (info) => {
        const list = [...windowMap.values()].filter((win) =>
          info?.windowTypes ? info.windowTypes.includes(win.type) : true
        );
        return list.map((win) => {
          const copy = { ...win };
          if (info?.populate) {
            copy.tabs = [...tabMap.values()]
              .filter((tab) => tab.windowId === win.id)
              .map((tab) => ({ ...tab }));
          }
          return copy;
        });
      },
      onFocusChanged: createEventEmitter(),
      onCreated: createEventEmitter(),
      onRemoved: createEventEmitter(),
    },
    tabs: {
      get: async (tabId) => {
        const found = tabMap.get(tabId);
        if (!found) {
          throw new Error(`No tab with id: ${tabId}`);
        }
        return { ...found };
      },
      query: async (queryInfo) =>
        [...tabMap.values()]
          .filter((tab) => {
            if (queryInfo?.windowId !== undefined && tab.windowId !== queryInfo.windowId) {
              return false;
            }
            if (queryInfo?.active !== undefined && Boolean(tab.active) !== queryInfo.active) {
              return false;
            }
            return true;
          })
          .map((tab) => ({ ...tab })),
      sendMessage: async (tabId, msg, opts) => {
        if (sendMessageHandler) {
          return sendMessageHandler(tabId, msg, opts);
        }
        return { page_focused: true };
      },
      onActivated: createEventEmitter(),
      onUpdated: createEventEmitter(),
      onRemoved: createEventEmitter(),
    },
  };

  return {
    api,
    windowMap,
    tabMap,
    storage,
    sentFrames,
    ports,
    warnings,
    logger: {
      warn: (...args) => warnings.push(args.join(" ")),
    },
  };
}

test("resolveHostName respects storage override and manifest update_url", () => {
  assert.equal(resolveHostName({}, undefined), HOST_NAME_DEV);
  assert.equal(resolveHostName({ update_url: "https://example.com/u" }, undefined), HOST_NAME_RELEASE);
  assert.equal(resolveHostName({ update_url: "https://example.com/u" }, HOST_NAME_DEV), HOST_NAME_DEV);
  assert.equal(resolveHostName({}, HOST_NAME_RELEASE), HOST_NAME_RELEASE);
  assert.equal(resolveHostName({}, "evil.host.name"), HOST_NAME_DEV);
});

test("persists instance_id, emits valid schema with monotonic seq, and deduplicates", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    windows: [{ id: 101, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 205, windowId: 101, active: true, url: "https://www.feishu.cn/home" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "deadbeef01020304",
  });
  await controller.start();
  await flushMicrotasks();

  assert.equal(mock.storage[INSTANCE_ID_STORAGE_KEY], "deadbeef01020304");
  assert.equal(mock.ports[0].name, HOST_NAME_RELEASE);
  assert.equal(mock.sentFrames.length, 1);
  const frame = mock.sentFrames[0];
  assert.deepEqual(frame, {
    v: 1,
    seq: 1,
    ts: clock.now(),
    instance_id: "deadbeef01020304",
    window_id: 101,
    tab_id: 205,
    window_count: 1,
    window_focused: true,
    page_focused: true,
    host: "feishu.cn",
  });
  assert.equal("browser_app_id" in frame, false);

  // Duplicate page_focus report should be deduplicated
  mock.api.runtime.onMessage.emit(
    { type: "page_focus", page_focused: true },
    {
      frameId: 0,
      documentId: "doc-1",
      documentLifecycle: "active",
      tab: { id: 205, windowId: 101, url: "https://www.feishu.cn/home", incognito: false },
    }
  );
  await flushMicrotasks();
  assert.equal(mock.sentFrames.length, 1);

  // SPA URL update within same host preserves page_focused and deduplicates
  mock.api.tabs.onUpdated.emit(
    205,
    { url: "https://www.feishu.cn/docs" },
    { id: 205, windowId: 101, url: "https://www.feishu.cn/docs", incognito: false }
  );
  await flushMicrotasks();
  assert.equal(mock.sentFrames.length, 1);

  controller.dispose();
});

test("asymmetric blur debounce (40ms) vs OS window unfocus preserving page_focused", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    windows: [{ id: 101, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 205, windowId: 101, active: true, url: "https://feishu.cn/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst1",
  });
  await controller.start();
  await flushMicrotasks();

  const sender = {
    frameId: 0,
    documentId: "doc-1",
    documentLifecycle: "active",
    tab: { id: 205, windowId: 101, url: "https://feishu.cn/", incognito: false },
  };

  // Brief Cmd+L blur cancelled by Esc refocus within 40ms
  mock.api.runtime.onMessage.emit({ type: "page_focus", page_focused: false }, sender);
  await clock.advanceBy(20);
  assert.equal(mock.sentFrames.length, 1, "still debouncing at 20ms");
  mock.api.runtime.onMessage.emit({ type: "page_focus", page_focused: true }, sender);
  await clock.advanceBy(BLUR_DEBOUNCE_MS);
  assert.equal(mock.sentFrames.length, 1, "cancelled by immediate refocus");

  // Real Cmd+L blur stays unfocused past 40ms
  mock.api.runtime.onMessage.emit({ type: "page_focus", page_focused: false }, sender);
  await clock.advanceBy(BLUR_DEBOUNCE_MS);
  assert.equal(mock.sentFrames.length, 2);
  assert.equal(mock.sentFrames[1].window_focused, true);
  assert.equal(mock.sentFrames[1].page_focused, false);

  // Refocus emits immediately (0ms)
  mock.api.runtime.onMessage.emit({ type: "page_focus", page_focused: true }, sender);
  await flushMicrotasks();
  assert.equal(mock.sentFrames.length, 3);
  assert.equal(mock.sentFrames[2].page_focused, true);

  // Window loses OS focus before blur check resolves -> preserves page_focused: true
  mock.windowMap.get(101).focused = false;
  mock.api.runtime.onMessage.emit({ type: "page_focus", page_focused: false }, sender);
  await clock.advanceBy(BLUR_DEBOUNCE_MS);
  assert.equal(mock.sentFrames.length, 4);
  assert.equal(mock.sentFrames[3].window_focused, false);
  assert.equal(mock.sentFrames[3].page_focused, true);

  controller.dispose();
});

test("WINDOW_ID_NONE uses 15ms micro-coalesce and ignores non-normal windows", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    windows: [
      { id: 1, type: "normal", focused: true, incognito: false },
      { id: 2, type: "app", focused: false, incognito: false },
      { id: 3, type: "popup", focused: false, incognito: false },
      { id: 4, type: "devtools", focused: false, incognito: false },
      { id: 5, type: "normal", focused: false, incognito: false },
    ],
    tabs: [
      { id: 10, windowId: 1, active: true, url: "https://feishu.cn/" },
      { id: 50, windowId: 5, active: true, url: "https://github.com/" },
    ],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst2",
  });
  await controller.start();
  await flushMicrotasks();
  assert.equal(mock.sentFrames[0].window_count, 2);

  // Rapid WINDOW_ID_NONE -> switch to normal window 5 within 15ms
  mock.api.windows.onFocusChanged.emit(-1);
  await clock.advanceBy(10);
  assert.equal(mock.sentFrames.length, 1, "coalesced under 15ms");
  mock.windowMap.get(1).focused = false;
  mock.windowMap.get(5).focused = true;
  mock.api.windows.onFocusChanged.emit(5);
  await clock.advanceBy(WINDOW_NONE_COALESCE_MS);
  assert.equal(mock.sentFrames.at(-1).window_id, 5);
  assert.equal(mock.sentFrames.at(-1).host, "github.com");
  assert.equal(mock.sentFrames.at(-1).window_focused, true);

  // Non-normal PWA window focus does NOT claim window_focused: true for window 2
  mock.windowMap.get(5).focused = false;
  mock.windowMap.get(2).focused = true;
  mock.api.windows.onFocusChanged.emit(2);
  await clock.advanceBy(WINDOW_NONE_COALESCE_MS);
  assert.equal(mock.sentFrames.at(-1).window_id, 5);
  assert.equal(mock.sentFrames.at(-1).window_focused, false);
  assert.equal(mock.sentFrames.at(-1).page_focused, true);

  controller.dispose();
});

test("incognito and non-http tabs always emit host: null and page_focused: false", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    windows: [
      { id: 1, type: "normal", focused: true, incognito: true },
      { id: 2, type: "normal", focused: false, incognito: false },
    ],
    tabs: [
      { id: 11, windowId: 1, active: true, url: "https://secret.example.com/", incognito: true },
      { id: 21, windowId: 2, active: true, url: "chrome://settings/", incognito: false },
    ],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst3",
  });
  await controller.start();
  await flushMicrotasks();
  assert.deepEqual(
    {
      host: mock.sentFrames[0].host,
      page_focused: mock.sentFrames[0].page_focused,
      window_focused: mock.sentFrames[0].window_focused,
    },
    { host: null, page_focused: false, window_focused: true }
  );

  // Switch to chrome://settings tab
  mock.windowMap.get(1).focused = false;
  mock.windowMap.get(2).focused = true;
  mock.api.windows.onFocusChanged.emit(2);
  await flushMicrotasks();
  assert.deepEqual(
    {
      window_id: mock.sentFrames.at(-1).window_id,
      host: mock.sentFrames.at(-1).host,
      page_focused: mock.sentFrames.at(-1).page_focused,
      window_focused: mock.sentFrames.at(-1).window_focused,
    },
    { window_id: 2, host: null, page_focused: false, window_focused: true }
  );

  controller.dispose();
});

test("tabs.onActivated handles 50ms query timeout (null), late reply, and receiving-end error (false)", async () => {
  const clock = createFakeClock();
  let pendingResolve;
  const mock = createMockApi({
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [
      { id: 10, windowId: 1, active: true, url: "https://feishu.cn/" },
      { id: 20, windowId: 1, active: false, url: "https://slow.example.com/" },
      { id: 30, windowId: 1, active: false, url: "https://chromewebstore.google.com/" },
    ],
    sendMessageHandler: (tabId) => {
      if (tabId === 20) {
        return new Promise((resolve) => {
          pendingResolve = resolve;
        });
      }
      if (tabId === 30) {
        return Promise.reject(new Error("Could not establish connection. Receiving end does not exist."));
      }
      return Promise.resolve({ page_focused: true });
    },
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst4",
  });
  await controller.start();
  await flushMicrotasks();

  // Slow tab emits page_focused: null after 50ms, then updates on late response
  mock.api.tabs.onActivated.emit({ tabId: 20, windowId: 1 });
  await clock.advanceBy(TAB_QUERY_TIMEOUT_MS);
  assert.equal(mock.sentFrames.at(-1).tab_id, 20);
  assert.equal(mock.sentFrames.at(-1).page_focused, null);
  assert.equal(mock.sentFrames.at(-1).host, "slow.example.com");

  pendingResolve({ page_focused: true });
  await flushMicrotasks();
  assert.equal(mock.sentFrames.at(-1).page_focused, true);

  // Non-injectable tab emits page_focused: false immediately
  mock.api.tabs.onActivated.emit({ tabId: 30, windowId: 1 });
  await flushMicrotasks();
  assert.equal(mock.sentFrames.at(-1).tab_id, 30);
  assert.equal(mock.sentFrames.at(-1).page_focused, false);
  assert.equal(mock.sentFrames.at(-1).host, "chromewebstore.google.com");

  controller.dispose();
});

test("cross-doc loading resets page_focused to null, rejects stale documentId and non-active lifecycle, and uses pendingUrl", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://feishu.cn/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst5",
  });
  await controller.start();
  await flushMicrotasks();

  // Register doc-1
  mock.api.runtime.onMessage.emit(
    { type: "page_focus", page_focused: true },
    {
      frameId: 0,
      documentId: "doc-1",
      documentLifecycle: "active",
      tab: { id: 10, windowId: 1, url: "https://feishu.cn/", incognito: false },
    }
  );
  await flushMicrotasks();

  // Prerender lifecycle report must be ignored
  mock.api.runtime.onMessage.emit(
    { type: "page_focus", page_focused: false },
    {
      frameId: 0,
      documentId: "doc-prerender",
      documentLifecycle: "prerender",
      tab: { id: 10, windowId: 1, url: "https://feishu.cn/", incognito: false },
    }
  );
  await clock.advanceBy(BLUR_DEBOUNCE_MS);
  assert.equal(mock.sentFrames.at(-1).page_focused, true);

  // Cross-doc loading with pendingUrl resets page_focused = null
  mock.api.tabs.onUpdated.emit(
    10,
    { status: "loading" },
    { id: 10, windowId: 1, url: "https://feishu.cn/", pendingUrl: "https://www.github.com/new" }
  );
  await flushMicrotasks();
  assert.equal(mock.sentFrames.at(-1).host, "github.com");
  assert.equal(mock.sentFrames.at(-1).page_focused, null);

  // Stale doc-1 report after cross-doc navigation must be ignored
  mock.api.runtime.onMessage.emit(
    { type: "page_focus", page_focused: true },
    {
      frameId: 0,
      documentId: "doc-1",
      documentLifecycle: "active",
      tab: { id: 10, windowId: 1, url: "https://feishu.cn/", incognito: false },
    }
  );
  await flushMicrotasks();
  assert.equal(mock.sentFrames.at(-1).page_focused, null);

  // New doc-2 is accepted
  mock.api.runtime.onMessage.emit(
    { type: "page_focus", page_focused: true },
    {
      frameId: 0,
      documentId: "doc-2",
      documentLifecycle: "active",
      tab: { id: 10, windowId: 1, url: "https://github.com/new", incognito: false },
    }
  );
  await flushMicrotasks();
  assert.equal(mock.sentFrames.at(-1).host, "github.com");
  assert.equal(mock.sentFrames.at(-1).page_focused, true);

  controller.dispose();
});

test("child frame_focus_hint triggers frameId 0 query_focus", async () => {
  const clock = createFakeClock();
  const queried = [];
  const mock = createMockApi({
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://feishu.cn/" }],
    sendMessageHandler: (tabId, msg, opts) => {
      queried.push({ tabId, msg, opts });
      if (queried.length === 1) {
        return Promise.resolve({ page_focused: true });
      }
      return Promise.resolve({ page_focused: false });
    },
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst6",
  });
  await controller.start();
  await flushMicrotasks();
  assert.equal(queried.length, 1);

  mock.api.runtime.onMessage.emit(
    { type: "frame_focus_hint" },
    {
      frameId: 42,
      documentLifecycle: "active",
      tab: { id: 10, windowId: 1, url: "https://feishu.cn/", incognito: false },
    }
  );
  await flushMicrotasks();
  assert.deepEqual(queried[1], {
    tabId: 10,
    msg: { type: "query_focus" },
    opts: { frameId: 0 },
  });
  await clock.advanceBy(BLUR_DEBOUNCE_MS);
  assert.equal(mock.sentFrames.at(-1).page_focused, false);

  controller.dispose();
});

test("handleRuntimeMessage allows own extension tab pages and rejects web content scripts", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://example.com/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst-ext-tab",
  });
  await controller.start();
  await flushMicrotasks();

  const ownPageSender = {
    id: "ext-id",
    tab: { id: 99, windowId: 1 },
    url: "chrome-extension://ext-id/popup.html",
  };

  let stateReply;
  const stateRet = mock.api.runtime.onMessage.emit(
    { type: "popup_get_state" },
    ownPageSender,
    (reply) => {
      stateReply = reply;
    }
  );
  assert.equal(stateRet[0], false);
  assert.deepEqual(stateReply, { connected: true, active_host: "example.com" });

  let rpcReply;
  const rpcRet = mock.api.runtime.onMessage.emit(
    { type: "popup_rpc", rpc: "get_sites_snapshot", params: { active_host: "example.com" } },
    ownPageSender,
    (reply) => {
      rpcReply = reply;
    }
  );
  assert.equal(rpcRet[0], true);
  await flushMicrotasks();
  const rpcMsg = mock.sentFrames.find((msg) => msg.rpc === "get_sites_snapshot");
  assert.ok(rpcMsg);
  mock.ports[0].onMessage.emit({
    req_id: rpcMsg.req_id,
    ok: true,
    data: { site_rows: [], input_sources: [] },
  });
  await flushMicrotasks();
  assert.deepEqual(rpcReply, {
    req_id: rpcMsg.req_id,
    ok: true,
    data: { site_rows: [], input_sources: [] },
  });

  let blockedReply = "untouched";
  const blockedRet = mock.api.runtime.onMessage.emit(
    { type: "popup_rpc", rpc: "apply_recommended_sites", params: {} },
    { id: "ext-id", tab: { id: 10, windowId: 1 }, url: "https://example.com/" },
    (reply) => {
      blockedReply = reply;
    }
  );
  assert.equal(blockedRet[0], undefined);
  assert.equal(blockedReply, "untouched");

  controller.dispose();
});

test("native port reconnect backoff flushes latest state and halts on permanent not-found error", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://feishu.cn/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst7",
  });
  await controller.start();
  await flushMicrotasks();
  assert.equal(mock.ports.length, 1);
  assert.equal(mock.sentFrames.length, 1);

  // First transient disconnect -> 250ms backoff + flush latest state with fresh seq
  mock.ports[0].triggerDisconnect("Native host has exited.");
  assert.deepEqual(clock.pendingDelays(), [RECONNECT_BACKOFF_MS[0]]);
  await clock.advanceBy(RECONNECT_BACKOFF_MS[0]);
  assert.equal(mock.ports.length, 2);
  assert.equal(mock.sentFrames.length, 2);
  assert.equal(mock.sentFrames[1].seq, 2);
  assert.equal(mock.sentFrames[1].host, "feishu.cn");

  // Second immediate disconnect -> 500ms backoff
  mock.ports[1].triggerDisconnect("Native host has exited.");
  assert.deepEqual(clock.pendingDelays(), [RECONNECT_BACKOFF_MS[1]]);
  await clock.advanceBy(RECONNECT_BACKOFF_MS[1]);
  assert.equal(mock.ports.length, 3);

  // Permanent not-found error -> halts retries and logs once
  mock.ports[2].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(controller.getState().permanentlyDisconnected, true);
  assert.equal(mock.warnings.length, 1);
  await clock.advanceBy(10000);
  assert.equal(mock.ports.length, 3);

  controller.dispose();
});

test("start registers MV3 listeners synchronously before storage.local resolves", async () => {
  const clock = createFakeClock();
  let resolveStorage;
  const storageGate = new Promise((resolve) => {
    resolveStorage = resolve;
  });
  const mock = createMockApi({
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://feishu.cn/" }],
  });
  const origGet = mock.api.storage.local.get;
  mock.api.storage.local.get = async (keys) => {
    await storageGate;
    return origGet(keys);
  };

  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst-sync",
  });

  const startPromise = controller.start();
  // Listeners must already be attached before storage promise resolves
  mock.api.tabs.onActivated.emit({ tabId: 10, windowId: 1 });
  resolveStorage();
  await startPromise;
  await flushMicrotasks();

  assert.equal(mock.sentFrames.length, 1);
  assert.equal(mock.sentFrames[0].host, "feishu.cn");
  assert.equal(mock.sentFrames[0].page_focused, true);

  controller.dispose();
});

test("returning from OS app directly to browser address bar re-queries frameId 0 instead of reusing stale true", async () => {
  const clock = createFakeClock();
  let currentPageFocus = true;
  const mock = createMockApi({
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://feishu.cn/" }],
    sendMessageHandler: () => Promise.resolve({ page_focused: currentPageFocus }),
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst-addrbar",
  });

  await controller.start();
  await flushMicrotasks();
  assert.equal(mock.sentFrames.at(-1).page_focused, true);

  // Switch away to another OS App (WINDOW_ID_NONE preserves page_focused: true for resume)
  mock.windowMap.get(1).focused = false;
  mock.api.windows.onFocusChanged.emit(-1);
  await clock.advanceBy(WINDOW_NONE_COALESCE_MS);
  assert.equal(mock.sentFrames.at(-1).window_focused, false);
  assert.equal(mock.sentFrames.at(-1).page_focused, true);

  // User clicks directly into Chrome address bar from other App -> document.hasFocus() is now false
  currentPageFocus = false;
  mock.windowMap.get(1).focused = true;
  mock.api.windows.onFocusChanged.emit(1);
  await flushMicrotasks();
  assert.equal(mock.sentFrames.at(-1).window_focused, true);
  assert.equal(mock.sentFrames.at(-1).page_focused, false);

  controller.dispose();
});

test("multi-window focus switch discards stale blur window check from previous window", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    windows: [
      { id: 10, type: "normal", focused: true, incognito: false },
      { id: 20, type: "normal", focused: false, incognito: false },
    ],
    tabs: [
      { id: 101, windowId: 10, active: true, url: "https://feishu.cn/" },
      { id: 202, windowId: 20, active: true, url: "https://github.com/" },
    ],
  });
  let resolveWindow10;
  let deferWindow10 = false;
  const origGetWindow = mock.api.windows.get;
  mock.api.windows.get = (windowId) => {
    if (deferWindow10 && windowId === 10) {
      return new Promise((resolve) => {
        resolveWindow10 = resolve;
      });
    }
    return origGetWindow(windowId);
  };

  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "inst-multi-win",
  });
  await controller.start();
  await flushMicrotasks();
  assert.equal(mock.sentFrames.at(-1).window_id, 10);
  assert.equal(mock.sentFrames.at(-1).host, "feishu.cn");

  deferWindow10 = true;
  mock.api.runtime.onMessage.emit(
    { type: "page_focus", page_focused: false },
    {
      frameId: 0,
      documentId: "doc-10",
      documentLifecycle: "active",
      tab: { id: 101, windowId: 10, url: "https://feishu.cn/", incognito: false },
    }
  );
  await flushMicrotasks();
  assert.equal(typeof resolveWindow10, "function");

  mock.windowMap.get(10).focused = false;
  mock.windowMap.get(20).focused = true;
  mock.api.windows.onFocusChanged.emit(20);
  await flushMicrotasks();
  const frameCountAfterSwitch = mock.sentFrames.length;
  assert.equal(mock.sentFrames.at(-1).window_id, 20);
  assert.equal(mock.sentFrames.at(-1).window_focused, true);
  assert.equal(mock.sentFrames.at(-1).host, "github.com");

  resolveWindow10({ id: 10, type: "normal", focused: false, incognito: false });
  await clock.advanceBy(BLUR_DEBOUNCE_MS);
  assert.equal(mock.sentFrames.length, frameCountAfterSwitch);
  assert.equal(controller.getState().lastState.window_id, 20);
  assert.equal(controller.getState().lastState.window_focused, true);
  assert.equal(controller.getState().lastState.host, "github.com");

  controller.dispose();
});

test("resolveHostName defaults Firefox gecko manifest to release host and honors dev override", () => {
  const firefoxManifest = JSON.parse(
    fs.readFileSync(path.join(EXT_DIR, "manifest.firefox.json"), "utf8")
  );
  assert.equal(resolveHostName(firefoxManifest, undefined), HOST_NAME_RELEASE);
  assert.equal(resolveHostName(firefoxManifest, HOST_NAME_DEV), HOST_NAME_DEV);
});

test("resolveHostNameCandidates orders fallback candidates and respects explicit overrides", () => {
  const firefoxManifest = JSON.parse(
    fs.readFileSync(path.join(EXT_DIR, "manifest.firefox.json"), "utf8")
  );
  assert.deepEqual(resolveHostNameCandidates({}, undefined), [HOST_NAME_DEV, HOST_NAME_RELEASE]);
  assert.deepEqual(
    resolveHostNameCandidates({ update_url: "https://example.com/u" }, undefined),
    [HOST_NAME_RELEASE, HOST_NAME_DEV]
  );
  assert.deepEqual(resolveHostNameCandidates(firefoxManifest, undefined), [
    HOST_NAME_RELEASE,
    HOST_NAME_DEV,
  ]);
  assert.deepEqual(resolveHostNameCandidates({}, HOST_NAME_DEV), [HOST_NAME_DEV]);
  assert.deepEqual(
    resolveHostNameCandidates({ update_url: "https://example.com/u" }, HOST_NAME_RELEASE),
    [HOST_NAME_RELEASE]
  );
});

test("unpacked extension falls back from missing dev host to release host and delivers frames", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    manifest: {},
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://feishu.cn/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "fb-unpacked",
  });
  await controller.start();
  await flushMicrotasks();

  assert.equal(mock.ports.length, 1);
  assert.equal(mock.ports[0].name, HOST_NAME_DEV);
  assert.equal(mock.sentFrames.length, 1);

  mock.ports[0].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(mock.ports.length, 2);
  assert.equal(mock.ports[1].name, HOST_NAME_RELEASE);
  assert.equal(controller.getState().hostName, HOST_NAME_RELEASE);
  assert.equal(controller.getState().connected, true);
  assert.equal(controller.getState().permanentlyDisconnected, false);
  assert.equal(mock.warnings.length, 0);
  assert.equal(mock.sentFrames.length, 2);
  assert.equal(mock.sentFrames[1].host, "feishu.cn");

  controller.dispose();
});

test("CWS extension falls back from missing release host to dev host", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    manifest: { update_url: "https://clients2.google.com/service/update2/crx" },
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://github.com/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "fb-cws",
  });
  await controller.start();
  await flushMicrotasks();

  assert.equal(mock.ports[0].name, HOST_NAME_RELEASE);
  mock.ports[0].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(mock.ports.length, 2);
  assert.equal(mock.ports[1].name, HOST_NAME_DEV);
  assert.equal(controller.getState().hostName, HOST_NAME_DEV);
  assert.equal(controller.getState().connected, true);
  assert.equal(controller.getState().permanentlyDisconnected, false);
  assert.equal(mock.warnings.length, 0);
  assert.equal(mock.sentFrames[1].host, "github.com");

  controller.dispose();
});

test("explicit storage host override does not fall back when missing", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    manifest: {},
    storageData: { [HOST_NAME_STORAGE_KEY]: HOST_NAME_RELEASE },
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://github.com/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "fb-override",
  });
  await controller.start();
  await flushMicrotasks();

  assert.equal(mock.ports.length, 1);
  assert.equal(mock.ports[0].name, HOST_NAME_RELEASE);
  mock.ports[0].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(mock.ports.length, 1);
  assert.equal(controller.getState().permanentlyDisconnected, true);
  assert.equal(mock.warnings.length, 1);
  assert.deepEqual(clock.pendingDelays(), []);

  controller.dispose();
});

test("cold-start concurrent sendRpc survives missing primary host and replays on fallback", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    manifest: {},
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://example.com/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "rpc-fb-cold",
  });
  const startPromise = controller.start();
  const rpcPromise = controller.sendRpc("get_sites_snapshot", { active_host: "example.com" });
  await startPromise;
  await flushMicrotasks();

  assert.equal(mock.ports.length, 1);
  assert.equal(mock.ports[0].name, HOST_NAME_DEV);
  assert.ok(mock.ports[0].sent.some((msg) => msg.req_id === "r1" && msg.rpc === "get_sites_snapshot"));

  mock.ports[0].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(mock.ports.length, 2);
  assert.equal(mock.ports[1].name, HOST_NAME_RELEASE);
  assert.ok(mock.ports[1].sent.some((msg) => msg.req_id === "r1" && msg.rpc === "get_sites_snapshot"));

  mock.ports[1].triggerMessage({
    req_id: "r1",
    ok: true,
    data: { site_rows: [], input_sources: [] },
  });
  assert.deepEqual(await rpcPromise, {
    req_id: "r1",
    ok: true,
    data: { site_rows: [], input_sources: [] },
  });
  assert.equal(controller.getState().connected, true);
  assert.equal(controller.getState().permanentlyDisconnected, false);
  assert.equal(mock.warnings.length, 0);

  controller.dispose();
});

test("sendRpc recovering from permanentlyDisconnected falls back and replays on fourth port", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    manifest: {},
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://example.com/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "rpc-fb-recover",
  });
  await controller.start();
  await flushMicrotasks();

  mock.ports[0].triggerDisconnect("Specified native messaging host not found.");
  mock.ports[1].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(controller.getState().permanentlyDisconnected, true);
  assert.equal(mock.ports.length, 2);

  const rpcPromise = controller.sendRpc("get_sites_snapshot", { active_host: "example.com" });
  await flushMicrotasks();
  assert.equal(mock.ports.length, 3);
  assert.equal(mock.ports[2].name, HOST_NAME_DEV);
  assert.ok(mock.ports[2].sent.some((msg) => msg.req_id === "r1"));

  mock.ports[2].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(mock.ports.length, 4);
  assert.equal(mock.ports[3].name, HOST_NAME_RELEASE);
  assert.ok(mock.ports[3].sent.some((msg) => msg.req_id === "r1" && msg.rpc === "get_sites_snapshot"));

  mock.ports[3].triggerMessage({
    req_id: "r1",
    ok: true,
    data: { site_rows: [], input_sources: [] },
  });
  assert.deepEqual(await rpcPromise, {
    req_id: "r1",
    ok: true,
    data: { site_rows: [], input_sources: [] },
  });
  assert.equal(controller.getState().permanentlyDisconnected, false);
  assert.equal(controller.getState().connected, true);

  controller.dispose();
});

test("both hosts missing during in-flight sendRpc settles disconnected with no pending timers", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    manifest: {},
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://example.com/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "rpc-fb-both-miss",
  });
  await controller.start();
  await flushMicrotasks();

  const rpcPromise = controller.sendRpc("get_sites_snapshot", {});
  await flushMicrotasks();
  assert.equal(mock.ports.length, 1);
  mock.ports[0].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(mock.ports.length, 2);
  mock.ports[1].triggerDisconnect("Specified native messaging host not found.");

  assert.deepEqual(await rpcPromise, {
    ok: false,
    error: "Disconnected from SwitchInput",
  });
  assert.equal(controller.getState().permanentlyDisconnected, true);
  assert.deepEqual(clock.pendingDelays(), []);

  controller.dispose();
});

test("Firefox manifest falls back on 'No such native application' and replays in-flight RPC", async () => {
  const firefoxManifest = JSON.parse(
    fs.readFileSync(path.join(TEST_DIR, "..", "manifest.firefox.json"), "utf8")
  );
  const clock = createFakeClock();
  const mock = createMockApi({
    manifest: firefoxManifest,
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://mozilla.org/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "rpc-fb-firefox",
  });
  await controller.start();
  await flushMicrotasks();

  assert.equal(mock.ports.length, 1);
  assert.equal(mock.ports[0].name, HOST_NAME_RELEASE);

  const rpcPromise = controller.sendRpc("get_sites_snapshot", { active_host: "mozilla.org" });
  await flushMicrotasks();
  mock.ports[0].triggerDisconnect("No such native application com.switchinput.host");

  assert.equal(mock.ports.length, 2);
  assert.equal(mock.ports[1].name, HOST_NAME_DEV);
  assert.ok(mock.ports[1].sent.some((msg) => msg.req_id === "r1" && msg.rpc === "get_sites_snapshot"));

  mock.ports[1].triggerMessage({
    req_id: "r1",
    ok: true,
    data: { site_rows: [], input_sources: [] },
  });
  assert.equal((await rpcPromise).ok, true);
  assert.equal(controller.getState().hostName, HOST_NAME_DEV);
  assert.equal(controller.getState().connected, true);
  assert.equal(controller.getState().permanentlyDisconnected, false);
  assert.equal(mock.warnings.length, 0);

  controller.dispose();
});

test("uploadedIconByHost evicts via bounded LRU and clears on rule clear, missing icon snapshot, and reconnect", async () => {
  assert.equal(MAX_UPLOADED_ICON_CACHE, 16);
  const clock = createFakeClock();
  const uploads = [];
  const mock = createMockApi({
    manifest: {},
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://first.example/", favIconUrl: "https://first.example/icon.png" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "lru-icon",
    extractFaviconBase64: async (host) => {
      uploads.push(host);
      return `png-${host}`;
    },
  });

  const replyOk = (portIndex = 0) => {
    const port = mock.ports[portIndex];
    for (const msg of port.sent) {
      if (msg.rpc === "cache_site_icon") {
        port.triggerMessage({ req_id: msg.req_id, ok: true, data: {} });
      }
    }
  };

  const visitHost = async (host, portIndex = 0) => {
    const url = `https://${host}/`;
    const favIconUrl = `https://${host}/icon.png`;
    mock.api.tabs.onUpdated.emit(
      10,
      { url, favIconUrl },
      { id: 10, windowId: 1, active: true, url, favIconUrl }
    );
    await flushMicrotasks();
    replyOk(portIndex);
    await flushMicrotasks();
  };

  await controller.start();
  await flushMicrotasks();
  replyOk(0);
  await flushMicrotasks();
  assert.equal(uploads.filter((h) => h === "first.example").length, 1);

  // Revisiting first.example hits cache
  await visitHost("first.example");
  assert.equal(uploads.filter((h) => h === "first.example").length, 1);

  // Visit 33 other unconfigured tabs to evict first.example from LRU
  for (let i = 1; i <= 33; i += 1) {
    await visitHost(`other-${i}.example`);
  }
  await visitHost("first.example");
  assert.equal(uploads.filter((h) => h === "first.example").length, 2);

  // Clearing a rule via set_site_rule(host, null) drops first.example so next visit re-uploads
  const clearPromise = controller.sendRpc("set_site_rule", {
    host: "WWW.first.example",
    input_id: null,
  });
  await flushMicrotasks();
  const clearMsg = mock.ports[0].sent.findLast((msg) => msg.rpc === "set_site_rule");
  mock.ports[0].triggerMessage({ req_id: clearMsg.req_id, ok: true, data: {} });
  assert.equal((await clearPromise).ok, true);

  await visitHost("first.example");
  assert.equal(uploads.filter((h) => h === "first.example").length, 3);

  // Snapshot row lacking icon_uri drops host from dedupe cache
  const snapPromise = controller.sendRpc("get_sites_snapshot", {});
  await flushMicrotasks();
  const snapMsg = mock.ports[0].sent.findLast((msg) => msg.rpc === "get_sites_snapshot");
  mock.ports[0].triggerMessage({
    req_id: snapMsg.req_id,
    ok: true,
    data: {
      site_rows: [{ id: "site:first.example", name: "first.example", icon_uri: null }],
      input_sources: [],
    },
  });
  assert.equal((await snapPromise).ok, true);

  await visitHost("first.example");
  assert.equal(uploads.filter((h) => h === "first.example").length, 4);

  // Reconnecting port clears dedupe cache
  mock.ports[0].triggerDisconnect("Desktop restarted");
  await clock.advanceBy(RECONNECT_BACKOFF_MS[0]);
  await flushMicrotasks();
  assert.equal(mock.ports.length, 2);
  await visitHost("first.example", 1);
  assert.equal(uploads.filter((h) => h === "first.example").length, 5);

  controller.dispose();
});

test("neither native host installed tries primary then fallback and halts cleanly", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    manifest: {},
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://github.com/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    logger: mock.logger,
    randomId: () => "fb-none",
  });
  await controller.start();
  await flushMicrotasks();

  assert.equal(mock.ports.length, 1);
  assert.equal(mock.ports[0].name, HOST_NAME_DEV);
  mock.ports[0].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(mock.ports.length, 2);
  assert.equal(mock.ports[1].name, HOST_NAME_RELEASE);
  mock.ports[1].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(mock.ports.length, 2);
  assert.equal(controller.getState().permanentlyDisconnected, true);
  assert.equal(mock.warnings.length, 1);
  assert.deepEqual(clock.pendingDelays(), []);

  controller.dispose();
});
