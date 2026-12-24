import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import {
  BLUR_DEBOUNCE_MS,
  WINDOW_NONE_COALESCE_MS,
  createBackgroundController,
} from "../background-core.js";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const HOST_MANIFEST = path.resolve(TEST_DIR, "../../switchinput-host/Cargo.toml");

function encodeNativeFrame(obj) {
  const json = Buffer.from(JSON.stringify(obj), "utf8");
  const header = Buffer.alloc(4);
  header.writeUInt32LE(json.length, 0);
  return Buffer.concat([header, json]);
}

function ensureHostBinary() {
  if (process.env.SWITCHINPUT_HOST_BIN && fs.existsSync(process.env.SWITCHINPUT_HOST_BIN)) {
    return process.env.SWITCHINPUT_HOST_BIN;
  }
  const debugBin = path.resolve(
    TEST_DIR,
    "../../switchinput-host/target/debug",
    process.platform === "win32" ? "switchinput-host.exe" : "switchinput-host"
  );
  if (!fs.existsSync(debugBin)) {
    const build = spawnSync("cargo", ["+1.99.1", "build", "--manifest-path", HOST_MANIFEST], {
      encoding: "utf8",
    });
    assert.equal(
      build.status,
      0,
      `Failed to build switchinput-host:\n${build.stdout}\n${build.stderr}`
    );
  }
  return debugBin;
}

function createEventEmitter() {
  const listeners = new Set();
  return {
    addListener: (fn) => listeners.add(fn),
    removeListener: (fn) => listeners.delete(fn),
    emit: (...args) => {
      for (const fn of [...listeners]) {
        fn(...args);
      }
    },
  };
}

function waitForCondition(predicate, timeoutMs = 4000, intervalMs = 15) {
  const deadline = Date.now() + timeoutMs;
  return new Promise((resolve, reject) => {
    const check = () => {
      if (predicate()) {
        resolve();
        return;
      }
      if (Date.now() >= deadline) {
        reject(new Error(`Timed out waiting for condition after ${timeoutMs}ms`));
        return;
      }
      setTimeout(check, intervalMs);
    };
    check();
  });
}

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

test("E2E background controller -> switchinput-host -> UDS IPC server", { skip: process.platform === "win32" }, async () => {
  const hostBin = ensureHostBinary();
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "switchinput-e2e-"));
  const sockPath = path.join(tmpDir, "ipc.sock");

  const receivedFrames = [];
  let handshake = null;

  const server = net.createServer((socket) => {
    let buffer = Buffer.alloc(0);
    socket.on("data", (chunk) => {
      buffer = Buffer.concat([buffer, chunk]);
      while (buffer.length >= 4) {
        const frameLen = buffer.readUInt32LE(0);
        if (buffer.length < 4 + frameLen) {
          break;
        }
        const payload = buffer.subarray(4, 4 + frameLen).toString("utf8");
        buffer = buffer.subarray(4 + frameLen);
        const parsed = JSON.parse(payload);
        if (!handshake) {
          handshake = parsed;
        } else {
          receivedFrames.push(parsed);
        }
      }
    });
  });

  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(sockPath, resolve);
  });

  let hostStdoutBytes = 0;
  let hostStderr = "";
  const hostProc = spawn(hostBin, [], {
    env: { ...process.env, SWITCHINPUT_IPC_PATH: sockPath },
    stdio: ["pipe", "pipe", "pipe"],
  });
  hostProc.stdout.on("data", (chunk) => {
    hostStdoutBytes += chunk.length;
  });
  hostProc.stderr.on("data", (chunk) => {
    hostStderr += chunk.toString("utf8");
  });

  const windowMap = new Map([
    [101, { id: 101, type: "normal", focused: true, incognito: false }],
    [102, { id: 102, type: "normal", focused: false, incognito: true }],
  ]);
  const tabMap = new Map([
    [201, { id: 201, windowId: 101, active: true, url: "https://www.feishu.cn/home", incognito: false }],
    [202, { id: 202, windowId: 101, active: false, url: "https://github.com/openai", incognito: false }],
    [301, { id: 301, windowId: 102, active: true, url: "https://secret.example.com/", incognito: true }],
  ]);

  const api = {
    runtime: {
      lastError: null,
      getManifest: () => ({ update_url: "https://clients2.google.com/service/update2/crx" }),
      onMessage: createEventEmitter(),
      connectNative: () => ({
        onDisconnect: createEventEmitter(),
        onMessage: createEventEmitter(),
        postMessage: (msg) => {
          hostProc.stdin.write(encodeNativeFrame(msg));
        },
        disconnect: () => {
          if (!hostProc.stdin.destroyed) {
            hostProc.stdin.end();
          }
        },
      }),
    },
    storage: {
      local: {
        get: async () => ({}),
        set: async () => {},
      },
    },
    windows: {
      WINDOW_ID_NONE: -1,
      get: async (windowId) => ({ ...windowMap.get(windowId) }),
      getAll: async (info) =>
        [...windowMap.values()]
          .filter((win) => (!info?.windowTypes ? true : info.windowTypes.includes(win.type)))
          .map((win) => ({
            ...win,
            tabs: info?.populate
              ? [...tabMap.values()].filter((tab) => tab.windowId === win.id).map((tab) => ({ ...tab }))
              : undefined,
          })),
      onFocusChanged: createEventEmitter(),
      onCreated: createEventEmitter(),
      onRemoved: createEventEmitter(),
    },
    tabs: {
      get: async (tabId) => ({ ...tabMap.get(tabId) }),
      query: async (q) =>
        [...tabMap.values()].filter(
          (tab) => tab.windowId === q.windowId && Boolean(tab.active) === q.active
        ),
      sendMessage: async () => ({ page_focused: true }),
      onActivated: createEventEmitter(),
      onUpdated: createEventEmitter(),
      onRemoved: createEventEmitter(),
    },
  };

  const controller = createBackgroundController(api, {
    randomId: () => "e2e0instance0001",
  });

  try {
    // 1. Site focus (feishu.cn)
    await controller.start();
    await waitForCondition(() => receivedFrames.length >= 1);

    const senderFeishu = {
      frameId: 0,
      documentId: "d1",
      documentLifecycle: "active",
      tab: tabMap.get(201),
    };

    // 2. Cmd+L blur (>= 40ms)
    api.runtime.onMessage.emit({ type: "page_focus", page_focused: false }, senderFeishu);
    await waitForCondition(() => receivedFrames.length >= 2);

    // 3. Esc immediate refocus
    api.runtime.onMessage.emit({ type: "page_focus", page_focused: true }, senderFeishu);
    await waitForCondition(() => receivedFrames.length >= 3);

    // 4. Tab switch to github.com
    tabMap.get(201).active = false;
    tabMap.get(202).active = true;
    api.tabs.onActivated.emit({ tabId: 202, windowId: 101 });
    await waitForCondition(() => receivedFrames.length >= 4);

    // 5. Switch to incognito window
    windowMap.get(101).focused = false;
    windowMap.get(102).focused = true;
    api.windows.onFocusChanged.emit(102);
    await waitForCondition(() => receivedFrames.length >= 5);

    // 6. Switch back to normal window, then OS app switch (WINDOW_ID_NONE) preserving page_focused
    windowMap.get(102).focused = false;
    windowMap.get(101).focused = true;
    api.windows.onFocusChanged.emit(101);
    await waitForCondition(() => receivedFrames.length >= 6);

    windowMap.get(101).focused = false;
    api.windows.onFocusChanged.emit(-1);
    await delay(WINDOW_NONE_COALESCE_MS + BLUR_DEBOUNCE_MS);
    await waitForCondition(() => receivedFrames.length >= 7);

    // Validate handshake
    assert.equal(handshake.proto, 1);
    assert.equal(typeof handshake.host_version, "string");
    assert.ok(handshake.host_version.length > 0);

    // Validate exact HostSiteFrame schema & monotonic seq on every frame
    const expectedKeys = [
      "host",
      "instance_id",
      "page_focused",
      "seq",
      "tab_id",
      "ts",
      "v",
      "window_count",
      "window_focused",
      "window_id",
    ].sort();
    for (let index = 0; index < receivedFrames.length; index += 1) {
      const frame = receivedFrames[index];
      assert.deepEqual(Object.keys(frame).sort(), expectedKeys);
      assert.equal(frame.v, 1);
      assert.equal(frame.instance_id, "e2e0instance0001");
      assert.equal(frame.seq, index + 1);
      assert.equal(typeof frame.ts, "number");
      assert.equal("browser_app_id" in frame, false);
    }

    assert.deepEqual(
      receivedFrames.map((item) => ({
        window_id: item.window_id,
        tab_id: item.tab_id,
        window_focused: item.window_focused,
        page_focused: item.page_focused,
        host: item.host,
      })),
      [
        { window_id: 101, tab_id: 201, window_focused: true, page_focused: true, host: "feishu.cn" },
        { window_id: 101, tab_id: 201, window_focused: true, page_focused: false, host: "feishu.cn" },
        { window_id: 101, tab_id: 201, window_focused: true, page_focused: true, host: "feishu.cn" },
        { window_id: 101, tab_id: 202, window_focused: true, page_focused: true, host: "github.com" },
        { window_id: 102, tab_id: 301, window_focused: true, page_focused: false, host: null },
        { window_id: 101, tab_id: 202, window_focused: true, page_focused: true, host: "github.com" },
        { window_id: 101, tab_id: 202, window_focused: false, page_focused: true, host: "github.com" },
      ]
    );

    // Clean EOF shutdown
    const exitPromise = new Promise((resolve) => hostProc.once("exit", resolve));
    controller.dispose();
    const exitCode = await exitPromise;
    assert.equal(exitCode, 0, `switchinput-host exited non-zero:\n${hostStderr}`);
    assert.equal(hostStdoutBytes, 0, "switchinput-host must never write to stdout");
  } finally {
    controller.dispose();
    if (hostProc.exitCode === null) {
      hostProc.kill("SIGTERM");
    }
    await new Promise((resolve) => server.close(resolve));
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
