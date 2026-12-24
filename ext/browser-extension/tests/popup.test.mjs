import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import {
  HOST_NAME_DEV,
  HOST_NAME_STORAGE_KEY,
  RPC_TIMEOUT_MS,
  createBackgroundController,
} from "../background-core.js";
import {
  badgeGlyph,
  buildPopupRows,
  chromiumFaviconUrl,
  createPopupController,
  inputTileState,
} from "../popup-core.js";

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
} = {}) {
  const windowMap = new Map(windows.map((win) => [win.id, { ...win }]));
  const tabMap = new Map(tabs.map((tab) => [tab.id, { ...tab }]));
  const storage = { ...storageData };
  const sentFrames = [];
  const ports = [];

  const runtime = {
    lastError: null,
    getManifest: () => manifest,
    onMessage: createEventEmitter(),
    connectNative(hostName) {
      const port = {
        name: hostName,
        error: null,
        onDisconnect: createEventEmitter(),
        onMessage: createEventEmitter(),
        postMessage(msg) {
          sentFrames.push(msg);
        },
        disconnect() {
          this.disconnected = true;
        },
        triggerMessage(msg) {
          this.onMessage.emit(msg);
        },
        triggerDisconnect(errorMessage) {
          runtime.lastError = errorMessage ? { message: errorMessage } : null;
          this.error = errorMessage ? { message: errorMessage } : null;
          this.onDisconnect.emit(this);
          runtime.lastError = null;
        },
      };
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
      get: async (windowId) => ({ ...windowMap.get(windowId) }),
      getAll: async (info) =>
        [...windowMap.values()]
          .filter((win) => (info?.windowTypes ? info.windowTypes.includes(win.type) : true))
          .map((win) => ({
            ...win,
            tabs: info?.populate
              ? [...tabMap.values()]
                  .filter((tab) => tab.windowId === win.id)
                  .map((tab) => ({ ...tab }))
              : undefined,
          })),
      onFocusChanged: createEventEmitter(),
      onCreated: createEventEmitter(),
      onRemoved: createEventEmitter(),
    },
    tabs: {
      get: async (tabId) => ({ ...tabMap.get(tabId) }),
      query: async (queryInfo) =>
        [...tabMap.values()].filter(
          (tab) => tab.windowId === queryInfo.windowId && Boolean(tab.active) === queryInfo.active
        ),
      sendMessage: async () => ({ page_focused: true }),
      onActivated: createEventEmitter(),
      onUpdated: createEventEmitter(),
      onRemoved: createEventEmitter(),
    },
  };

  return { api, sentFrames, ports };
}

test("manifests configure popup action and Chromium-only favicon permission", () => {
  const chromium = JSON.parse(fs.readFileSync(path.join(EXT_DIR, "manifest.json"), "utf8"));
  const firefox = JSON.parse(fs.readFileSync(path.join(EXT_DIR, "manifest.firefox.json"), "utf8"));
  const expectedIcons = {
    16: "icons/icon-16.png",
    32: "icons/icon-32.png",
    48: "icons/icon-48.png",
    128: "icons/icon-128.png",
  };
  const expectedDefaultIcon = {
    16: "icons/icon-16.png",
    32: "icons/icon-32.png",
  };

  assert.deepEqual(chromium.icons, expectedIcons);
  assert.deepEqual(firefox.icons, expectedIcons);
  assert.deepEqual(chromium.action, {
    default_popup: "popup.html",
    default_title: "SwitchInput",
    default_icon: expectedDefaultIcon,
  });
  assert.deepEqual(firefox.action, {
    default_popup: "popup.html",
    default_title: "SwitchInput",
    default_icon: expectedDefaultIcon,
  });
  assert.equal(chromium.permissions.includes("favicon"), true);
  assert.equal(firefox.permissions.includes("favicon"), false);
});

test("Chromium manifest pins RSA key deriving expected extension ID while Firefox omits key", () => {
  const chromium = JSON.parse(fs.readFileSync(path.join(EXT_DIR, "manifest.json"), "utf8"));
  const firefox = JSON.parse(fs.readFileSync(path.join(EXT_DIR, "manifest.firefox.json"), "utf8"));
  assert.equal(typeof chromium.key, "string");
  assert.ok(chromium.key.length > 0);
  const der = Buffer.from(chromium.key, "base64");
  const digest = createHash("sha256").update(der).digest("hex").slice(0, 32);
  const derivedId = [...digest]
    .map((ch) => String.fromCharCode("a".charCodeAt(0) + parseInt(ch, 16)))
    .join("");
  assert.equal(derivedId, "lbbcpdfniommgoaafnopdfmncgcpomfi");
  assert.equal("key" in firefox, false);
});

test("manifest icon files exist with valid PNG signatures", () => {
  const expectedIcons = {
    16: "icons/icon-16.png",
    32: "icons/icon-32.png",
    48: "icons/icon-48.png",
    128: "icons/icon-128.png",
  };

  const pngSignature = Buffer.from([0x89, 0x50, 0x4e, 0x47]);
  for (const relPath of Object.values(expectedIcons)) {
    const filePath = path.join(EXT_DIR, relPath);
    assert.equal(fs.existsSync(filePath), true, `missing icon file: ${relPath}`);
    const header = fs.readFileSync(filePath).subarray(0, 4);
    assert.deepEqual(header, pngSignature, `invalid PNG signature: ${relPath}`);
  }
});

test("popup.html uses minimal edge-to-edge list without search or card wrappers", () => {
  const html = fs.readFileSync(path.join(EXT_DIR, "popup.html"), "utf8");

  assert.equal(html.includes("search-input"), false);
  assert.equal(html.includes("popup-header"), false);
  assert.equal(html.includes('class="card"'), false);

  assert.equal(html.includes('id="site-list"'), true);
  assert.equal(html.includes('id="state-panel"'), true);
  assert.equal(html.includes('id="apply-bar"'), true);
  assert.equal(html.includes('id="apply-btn"'), true);
  assert.equal(html.includes('id="inline-error"'), true);
});

test("badgeGlyph matches SwitchInput Desktop rules", () => {
  assert.equal(badgeGlyph("com.apple.keylayout.ABC", "ABC"), "A");
  assert.equal(badgeGlyph("com.apple.keylayout.abc", null), "A");
  assert.equal(badgeGlyph("com.apple.keylayout.US", "US"), "U.S.");
  assert.equal(badgeGlyph("com.apple.keylayout.US", "U.S."), "U.S.");
  assert.equal(badgeGlyph("com.apple.inputmethod.SCIM.ITABC", "中文"), "中");
  assert.equal(badgeGlyph("com.apple.inputmethod.SCIM.ITABC", "汉语"), "中");
  assert.equal(badgeGlyph("com.example.rime", "鼠"), "鼠");
  assert.equal(badgeGlyph("com.example.customLayoutName", ""), "custom");
  assert.equal(badgeGlyph(null, null), "IME");
});

test("inputTileState classifies selected, recommended, and idle", () => {
  const row = { configured_input_id: "abc", recommended_input_id: "pinyin" };
  assert.equal(inputTileState(row, { id: "abc" }), "selected");
  assert.equal(inputTileState(row, { id: "pinyin" }), "recommended");
  assert.equal(inputTileState(row, { id: "rime" }), "idle");
});

test("chromiumFaviconUrl generates local _favicon URLs and rejects invalid hosts", () => {
  const runtimeGetUrl = (p) => `chrome-extension://abcdef${p}`;
  assert.equal(
    chromiumFaviconUrl(runtimeGetUrl, "www.Feishu.cn"),
    "chrome-extension://abcdef/_favicon/?pageUrl=https%3A%2F%2Ffeishu.cn%2F&size=32"
  );
  assert.equal(
    chromiumFaviconUrl(runtimeGetUrl, "alpha.test", "http://www.alpha.test:18921/app"),
    "chrome-extension://abcdef/_favicon/?pageUrl=http%3A%2F%2Fwww.alpha.test%3A18921%2Fapp&size=32"
  );
  assert.equal(
    chromiumFaviconUrl(runtimeGetUrl, "localhost", "http://localhost:3000/"),
    "chrome-extension://abcdef/_favicon/?pageUrl=http%3A%2F%2Flocalhost%3A3000%2F&size=32"
  );
  assert.equal(
    chromiumFaviconUrl(runtimeGetUrl, "alpha.test", "http://other.test:18921/"),
    "chrome-extension://abcdef/_favicon/?pageUrl=https%3A%2F%2Falpha.test%2F&size=32"
  );
  assert.equal(
    chromiumFaviconUrl(runtimeGetUrl, "alpha.test", "chrome://settings/"),
    "chrome-extension://abcdef/_favicon/?pageUrl=https%3A%2F%2Falpha.test%2F&size=32"
  );
  assert.equal(
    chromiumFaviconUrl(runtimeGetUrl, "alpha.test", "not a url"),
    "chrome-extension://abcdef/_favicon/?pageUrl=https%3A%2F%2Falpha.test%2F&size=32"
  );
  assert.equal(chromiumFaviconUrl(runtimeGetUrl, ""), null);
  assert.equal(chromiumFaviconUrl(runtimeGetUrl, "bad host"), null);
  assert.equal(chromiumFaviconUrl(null, "feishu.cn"), null);
});

test("buildPopupRows pins active host, computes parent inheritance, preserves subdomain precedence, and filters", () => {
  const snapshot = {
    site_rows: [
      {
        id: "site:github.com",
        name: "github.com",
        kind: "site",
        icon_uri: null,
        configured_input_id: "abc",
        recommended_input_id: null,
        is_active: false,
      },
      {
        id: "site:feishu.cn",
        name: "feishu.cn",
        kind: "site",
        icon_uri: null,
        configured_input_id: "pinyin",
        recommended_input_id: null,
        is_active: false,
      },
      {
        id: "site:admin.feishu.cn",
        name: "admin.feishu.cn",
        kind: "site",
        icon_uri: null,
        configured_input_id: "abc",
        recommended_input_id: null,
        is_active: false,
      },
      {
        id: "site:help.sub.feishu.cn",
        name: "help.sub.feishu.cn",
        kind: "site",
        icon_uri: null,
        configured_input_id: null,
        recommended_input_id: null,
        is_active: false,
      },
      {
        id: "site:sub.feishu.cn",
        name: "sub.feishu.cn",
        kind: "site",
        icon_uri: null,
        configured_input_id: "abc",
        recommended_input_id: null,
        is_active: false,
      },
    ],
  };

  // Active host absent from site_rows is pinned at index 0 with parent inheritance
  const rowsPinned = buildPopupRows(snapshot, "www.docs.feishu.cn", "");
  assert.equal(rowsPinned[0].name, "docs.feishu.cn");
  assert.equal(rowsPinned[0].id, "site:docs.feishu.cn");
  assert.equal(rowsPinned[0].is_active, true);
  assert.equal(rowsPinned[0].inherited_from, "feishu.cn");
  assert.equal(rowsPinned.length, 6);

  // Configured subdomain does NOT inherit from parent
  const adminRow = rowsPinned.find((row) => row.name === "admin.feishu.cn");
  assert.equal(adminRow.inherited_from, null);

  // Nearest configured parent wins for nested subdomain
  const helpRow = rowsPinned.find((row) => row.name === "help.sub.feishu.cn");
  assert.equal(helpRow.inherited_from, "sub.feishu.cn");

  // Existing active host moves to index 0 without duplication
  const rowsExisting = buildPopupRows(snapshot, "feishu.cn", "");
  assert.equal(rowsExisting.length, 5);
  assert.equal(rowsExisting[0].name, "feishu.cn");
  assert.equal(rowsExisting[0].is_active, true);
  assert.equal(rowsExisting.filter((row) => row.is_active).length, 1);

  // Case-insensitive query filtering
  const filtered = buildPopupRows(snapshot, "docs.feishu.cn", "GIT");
  assert.deepEqual(
    filtered.map((row) => row.name),
    ["github.com"]
  );
});

test("createPopupController handles snapshot load, rule toggle, apply recommended, offline retry, and one-shot icon upload", async () => {
  const calls = [];
  let online = true;
  let iconExtractions = 0;
  let snapshotState = {
    input_sources: [
      { id: "abc", name: "ABC", short_label: "ABC", icon_uri: null },
      { id: "pinyin", name: "Pinyin", short_label: "中文", icon_uri: null },
    ],
    site_rows: [
      {
        id: "site:docs.feishu.cn",
        name: "docs.feishu.cn",
        kind: "site",
        icon_uri: null,
        configured_input_id: "pinyin",
        recommended_input_id: null,
        is_active: true,
      },
      {
        id: "site:github.com",
        name: "github.com",
        kind: "site",
        icon_uri: null,
        configured_input_id: null,
        recommended_input_id: "abc",
        is_active: false,
      },
    ],
    pending_site_recommend_count: 1,
    active_site_host: "docs.feishu.cn",
    browser_app_input_id: "abc",
    browser_app_name: "Google Chrome",
  };

  const controller = createPopupController({
    getActiveTab: async () => ({ host: "www.docs.feishu.cn", favIconUrl: null }),
    extractLocalIconBase64: async (host) => {
      iconExtractions += 1;
      return `base64-for-${host}`;
    },
    rpc: async (method, params) => {
      calls.push({ method, params });
      if (!online) {
        return { ok: false, error: "SwitchInput desktop is not running" };
      }
      if (method === "get_sites_snapshot") {
        return { ok: true, data: structuredClone(snapshotState) };
      }
      if (method === "set_site_rule") {
        const target = snapshotState.site_rows.find((row) => row.name === params.host);
        if (target) {
          target.configured_input_id = params.input_id;
        }
        return { ok: true, data: structuredClone(snapshotState) };
      }
      if (method === "apply_recommended_sites") {
        snapshotState = {
          ...snapshotState,
          pending_site_recommend_count: 0,
          site_rows: snapshotState.site_rows.map((row) =>
            row.recommended_input_id && !row.configured_input_id
              ? { ...row, configured_input_id: row.recommended_input_id, recommended_input_id: null }
              : row
          ),
        };
        return { ok: true, data: structuredClone(snapshotState) };
      }
      if (method === "cache_site_icon") {
        return { ok: true, data: {} };
      }
      return { ok: false, error: "Unknown RPC" };
    },
  });

  // Initial load triggers get_sites_snapshot and one-shot cache_site_icon for active configured site
  await controller.load();
  await flushMicrotasks();
  assert.equal(controller.getState().status, "ready");
  assert.equal(controller.getState().rows[0].name, "docs.feishu.cn");
  assert.deepEqual(calls[0], {
    method: "get_sites_snapshot",
    params: { active_host: "docs.feishu.cn" },
  });
  assert.equal(
    calls.filter((c) => c.method === "cache_site_icon" && c.params.host === "docs.feishu.cn").length,
    1
  );

  // Clicking selected source clears it (input_id: null) without re-uploading icon
  await controller.toggleSource("docs.feishu.cn", "pinyin");
  await flushMicrotasks();
  assert.deepEqual(
    calls.find((c) => c.method === "set_site_rule"),
    { method: "set_site_rule", params: { host: "docs.feishu.cn", input_id: null } }
  );
  assert.equal(controller.getState().rows[0].configured_input_id, null);

  // Configuring github.com uploads its icon once
  await controller.toggleSource("github.com", "abc");
  await flushMicrotasks();
  assert.equal(
    calls.filter((c) => c.method === "cache_site_icon" && c.params.host === "github.com").length,
    1
  );
  const extractionsBeforeSecond = iconExtractions;
  await controller.toggleSource("github.com", "pinyin");
  await flushMicrotasks();
  assert.equal(iconExtractions, extractionsBeforeSecond);

  // Search filter works locally without extra RPC calls
  const callsBeforeSearch = calls.length;
  controller.setQuery("git");
  assert.deepEqual(
    controller.getState().rows.map((row) => row.name),
    ["github.com"]
  );
  assert.equal(calls.length, callsBeforeSearch);

  // Apply recommendations
  await controller.applyRecommended();
  assert.equal(calls.at(-1).method, "apply_recommended_sites");
  assert.equal(controller.getState().snapshot.pending_site_recommend_count, 0);

  // Offline error and retry recovery
  online = false;
  await controller.load();
  assert.equal(controller.getState().status, "error");
  assert.equal(controller.getState().error, "SwitchInput desktop is not running");

  online = true;
  await controller.retry();
  assert.equal(controller.getState().status, "ready");
});

test("background-core handles bidirectional RPC, disconnect cleanup, timeout, and popup_rpc sender guard", async () => {
  const clock = createFakeClock();
  const mock = createMockApi({
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://docs.feishu.cn/" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    randomId: () => "rpc-inst",
  });
  await controller.start();
  await flushMicrotasks();

  // popup_get_state works without sender.tab
  let stateReply;
  const stateRet = mock.api.runtime.onMessage.emit(
    { type: "popup_get_state" },
    { id: "ext-id" },
    (reply) => {
      stateReply = reply;
    }
  );
  assert.equal(stateRet[0], false);
  assert.deepEqual(stateReply, { connected: true, active_host: "docs.feishu.cn" });

  // popup_rpc returns true (async channel) and resolves matching req_id
  let rpcReply;
  const rpcRet = mock.api.runtime.onMessage.emit(
    { type: "popup_rpc", rpc: "get_sites_snapshot", params: { active_host: "docs.feishu.cn" } },
    { id: "ext-id" },
    (reply) => {
      rpcReply = reply;
    }
  );
  assert.equal(rpcRet[0], true);
  await flushMicrotasks();
  const rpcMsg = mock.sentFrames.find((msg) => msg.rpc === "get_sites_snapshot");
  assert.ok(rpcMsg);
  assert.equal(rpcMsg.req_id, "r1");

  // Unrelated message ignored
  mock.ports[0].triggerMessage({ req_id: "other", ok: true, data: {} });
  assert.equal(rpcReply, undefined);

  mock.ports[0].triggerMessage({ req_id: "r1", ok: true, data: { site_rows: [], input_sources: [] } });
  await flushMicrotasks();
  assert.deepEqual(rpcReply, {
    req_id: "r1",
    ok: true,
    data: { site_rows: [], input_sources: [] },
  });

  // Host error envelope forwarded
  const errPromise = controller.sendRpc("set_site_rule", { host: "a.com", input_id: "abc" });
  await flushMicrotasks();
  mock.ports[0].triggerMessage({ req_id: "r2", ok: false, error: "bad rule" });
  assert.deepEqual(await errPromise, { req_id: "r2", ok: false, error: "bad rule" });

  // Content-script sender (sender.tab != null) cannot invoke popup_rpc
  let blockedReply = "untouched";
  const blockedRet = mock.api.runtime.onMessage.emit(
    { type: "popup_rpc", rpc: "apply_recommended_sites", params: {} },
    { id: "ext-id", tab: { id: 10, windowId: 1 } },
    (reply) => {
      blockedReply = reply;
    }
  );
  assert.equal(blockedRet[0], undefined);
  assert.equal(blockedReply, "untouched");

  // RPC timeout settles cleanly
  const timeoutPromise = controller.sendRpc("get_sites_snapshot", {});
  await clock.advanceBy(RPC_TIMEOUT_MS);
  assert.deepEqual(await timeoutPromise, { ok: false, error: "SwitchInput RPC timed out" });

  // Disconnect rejects/settles pending RPC cleanly
  const pendingPromise = controller.sendRpc("apply_recommended_sites", {});
  await flushMicrotasks();
  mock.ports[0].triggerDisconnect("Native host has exited.");
  assert.deepEqual(await pendingPromise, { ok: false, error: "Disconnected from SwitchInput" });

  // Permanent disconnect returns not-running error
  mock.ports[0].triggerDisconnect("Specified native messaging host not found.");
  controller.dispose();
  assert.deepEqual(await controller.sendRpc("get_sites_snapshot", {}), {
    ok: false,
    error: "Disconnected from SwitchInput",
  });
});

test("popup_rpc waits for storage config before connecting native host", async () => {
  const clock = createFakeClock();
  let resolveStorage;
  const gate = new Promise((resolve) => {
    resolveStorage = resolve;
  });
  const mock = createMockApi({
    storageData: { [HOST_NAME_STORAGE_KEY]: HOST_NAME_DEV },
  });
  const origGet = mock.api.storage.local.get;
  mock.api.storage.local.get = async (keys) => {
    await gate;
    return origGet(keys);
  };
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    randomId: () => "cfg-inst",
  });
  const startPromise = controller.start();
  const rpcPromise = controller.sendRpc("get_sites_snapshot", { active_host: null });
  await flushMicrotasks();
  assert.equal(mock.ports.length, 0);

  resolveStorage();
  await startPromise;
  await flushMicrotasks();
  assert.equal(mock.ports.length, 1);
  assert.equal(mock.ports[0].name, HOST_NAME_DEV);
  mock.ports[0].triggerMessage({ req_id: "r1", ok: true, data: { site_rows: [], input_sources: [] } });
  assert.equal((await rpcPromise).ok, true);

  controller.dispose();
});

test("explicit popup sendRpc clears permanentlyDisconnected and reconnects", async () => {
  const clock = createFakeClock();
  const mock = createMockApi();
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    randomId: () => "retry-inst",
  });
  await controller.start();
  assert.equal(mock.ports.length, 1);

  mock.ports[0].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(mock.ports.length, 2);
  assert.equal(controller.getState().permanentlyDisconnected, false);
  mock.ports[1].triggerDisconnect("Specified native messaging host not found.");
  assert.equal(controller.getState().permanentlyDisconnected, true);

  const rpcPromise = controller.sendRpc("get_sites_snapshot", { active_host: "example.com" });
  await flushMicrotasks();
  assert.equal(mock.ports.length, 3);
  assert.equal(controller.getState().permanentlyDisconnected, false);
  mock.ports[2].triggerMessage({
    req_id: "r1",
    ok: true,
    data: { site_rows: [], input_sources: [] },
  });
  assert.equal((await rpcPromise).ok, true);

  controller.dispose();
});

test("background-core caches active non-incognito favicons on load and onUpdated with deduping", async () => {
  const clock = createFakeClock();
  const extracted = [];
  const mock = createMockApi({
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [{ id: 10, windowId: 1, active: true, url: "https://new-site.example/page" }],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    randomId: () => "icon-inst",
    extractFaviconBase64: async (host, tabUrl, favIconUrl) => {
      extracted.push({ host, tabUrl, favIconUrl });
      return `png-${extracted.length}`;
    },
  });
  await controller.start();
  await flushMicrotasks();

  // Active tab without favIconUrl does not cache yet
  assert.equal(extracted.length, 0);
  assert.equal(mock.sentFrames.filter((msg) => msg.rpc === "cache_site_icon").length, 0);

  // favIconUrl update without url change triggers caching
  mock.api.tabs.onUpdated.emit(
    10,
    { favIconUrl: "https://new-site.example/favicon-1.ico" },
    { id: 10, windowId: 1, active: true, url: "https://new-site.example/page" }
  );
  await flushMicrotasks();
  assert.deepEqual(extracted, [
    {
      host: "new-site.example",
      tabUrl: "https://new-site.example/page",
      favIconUrl: "https://new-site.example/favicon-1.ico",
    },
  ]);
  const firstCacheRpc = mock.sentFrames.find((msg) => msg.rpc === "cache_site_icon");
  assert.ok(firstCacheRpc);
  assert.deepEqual(firstCacheRpc.params, { host: "new-site.example", png_base64: "png-1" });
  mock.ports[0].triggerMessage({ req_id: firstCacheRpc.req_id, ok: true, data: {} });
  await flushMicrotasks();

  // Identical (host, favIconUrl) is deduplicated even on status complete
  mock.api.tabs.onUpdated.emit(
    10,
    { status: "complete", favIconUrl: "https://new-site.example/favicon-1.ico" },
    {
      id: 10,
      windowId: 1,
      active: true,
      url: "https://new-site.example/page",
      favIconUrl: "https://new-site.example/favicon-1.ico",
    }
  );
  await flushMicrotasks();
  assert.equal(extracted.length, 1);
  assert.equal(mock.sentFrames.filter((msg) => msg.rpc === "cache_site_icon").length, 1);

  // Changed favIconUrl re-uploads
  mock.api.tabs.onUpdated.emit(
    10,
    { favIconUrl: "https://new-site.example/favicon-2.png" },
    {
      id: 10,
      windowId: 1,
      active: true,
      url: "https://new-site.example/page",
      favIconUrl: "https://new-site.example/favicon-2.png",
    }
  );
  await flushMicrotasks();
  assert.equal(extracted.length, 2);
  const secondCacheRpc = mock.sentFrames.filter((msg) => msg.rpc === "cache_site_icon")[1];
  assert.deepEqual(secondCacheRpc.params, { host: "new-site.example", png_base64: "png-2" });
  mock.ports[0].triggerMessage({ req_id: secondCacheRpc.req_id, ok: true, data: {} });
  await flushMicrotasks();

  // Incognito tab update never extracts or uploads
  mock.api.tabs.onUpdated.emit(
    10,
    { favIconUrl: "https://secret.example/favicon.ico" },
    {
      id: 10,
      windowId: 1,
      active: true,
      incognito: true,
      url: "https://secret.example/",
      favIconUrl: "https://secret.example/favicon.ico",
    }
  );
  await flushMicrotasks();
  assert.equal(extracted.length, 2);
  assert.equal(mock.sentFrames.filter((msg) => msg.rpc === "cache_site_icon").length, 2);

  controller.dispose();
});

test("background-core caches favicon immediately on initial active tab and skips incognito window", async () => {
  const clock = createFakeClock();
  const extracted = [];
  const mock = createMockApi({
    windows: [{ id: 1, type: "normal", focused: true, incognito: false }],
    tabs: [
      {
        id: 11,
        windowId: 1,
        active: true,
        url: "https://ready.example/",
        favIconUrl: "https://ready.example/icon.png",
      },
    ],
  });
  const controller = createBackgroundController(mock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    randomId: () => "icon-init",
    extractFaviconBase64: async (host, tabUrl, favIconUrl) => {
      extracted.push({ host, tabUrl, favIconUrl });
      return "init-png";
    },
  });
  await controller.start();
  await flushMicrotasks();
  assert.deepEqual(extracted, [
    {
      host: "ready.example",
      tabUrl: "https://ready.example/",
      favIconUrl: "https://ready.example/icon.png",
    },
  ]);
  assert.equal(mock.sentFrames.filter((msg) => msg.rpc === "cache_site_icon").length, 1);
  controller.dispose();

  const incExtracted = [];
  const incMock = createMockApi({
    windows: [{ id: 2, type: "normal", focused: true, incognito: true }],
    tabs: [
      {
        id: 22,
        windowId: 2,
        active: true,
        incognito: true,
        url: "https://private.example/",
        favIconUrl: "https://private.example/icon.png",
      },
    ],
  });
  const incController = createBackgroundController(incMock.api, {
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    randomId: () => "icon-inc",
    extractFaviconBase64: async (host) => {
      incExtracted.push(host);
      return "should-not-upload";
    },
  });
  await incController.start();
  await flushMicrotasks();
  assert.equal(incExtracted.length, 0);
  assert.equal(incMock.sentFrames.filter((msg) => msg.rpc === "cache_site_icon").length, 0);
  incController.dispose();
});

test("createPopupController uploads icon on load for unconfigured active site absent from site_rows", async () => {
  const calls = [];
  const extracted = [];
  const controller = createPopupController({
    getActiveTab: async () => ({
      host: "www.unconfigured.example",
      url: "https://www.unconfigured.example/docs",
      favIconUrl: "https://www.unconfigured.example/favicon.ico",
    }),
    extractLocalIconBase64: async (host, favIconUrl, tabUrl) => {
      extracted.push({ host, favIconUrl, tabUrl });
      return "unconfigured-png";
    },
    rpc: async (method, params) => {
      calls.push({ method, params });
      if (method === "get_sites_snapshot") {
        return {
          ok: true,
          data: {
            input_sources: [{ id: "abc", name: "ABC", short_label: "ABC", icon_uri: null }],
            site_rows: [
              {
                id: "site:cached.example",
                name: "cached.example",
                kind: "site",
                icon_uri: "data:image/png;base64,AAAA",
                configured_input_id: "abc",
                recommended_input_id: null,
              },
            ],
            pending_site_recommend_count: 0,
            active_site_host: "unconfigured.example",
          },
        };
      }
      if (method === "cache_site_icon") {
        return { ok: true, data: {} };
      }
      return { ok: false, error: "Unknown RPC" };
    },
  });

  await controller.load();
  await flushMicrotasks();

  assert.deepEqual(extracted, [
    {
      host: "unconfigured.example",
      favIconUrl: "https://www.unconfigured.example/favicon.ico",
      tabUrl: "https://www.unconfigured.example/docs",
    },
  ]);
  assert.deepEqual(
    calls.filter((call) => call.method === "cache_site_icon"),
    [
      {
        method: "cache_site_icon",
        params: { host: "unconfigured.example", png_base64: "unconfigured-png" },
      },
    ]
  );
});
