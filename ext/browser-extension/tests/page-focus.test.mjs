import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";

globalThis.__SWITCHINPUT_DISABLE_AUTO_INIT__ = true;
const require = createRequire(import.meta.url);
const { createPageFocusController } = require("../page-focus.js");

function createFakeTimers() {
  let nowMs = 0;
  let nextId = 1;
  const tasks = new Map();

  return {
    setTimeout(fn, delay) {
      const id = nextId++;
      tasks.set(id, { id, fn, runAt: nowMs + delay, interval: null });
      return id;
    },
    clearTimeout(id) {
      tasks.delete(id);
    },
    setInterval(fn, interval) {
      const id = nextId++;
      tasks.set(id, { id, fn, runAt: nowMs + interval, interval });
      return id;
    },
    clearInterval(id) {
      tasks.delete(id);
    },
    advanceBy(ms) {
      const target = nowMs + ms;
      while (true) {
        let earliest = null;
        for (const task of tasks.values()) {
          if (task.runAt <= target && (!earliest || task.runAt < earliest.runAt)) {
            earliest = task;
          }
        }
        if (!earliest) {
          break;
        }
        nowMs = earliest.runAt;
        if (earliest.interval === null) {
          tasks.delete(earliest.id);
        } else {
          earliest.runAt = nowMs + earliest.interval;
        }
        earliest.fn();
      }
      nowMs = target;
    },
    activeCount: () => tasks.size,
  };
}

function createFakeTarget() {
  const listeners = new Map();
  return {
    addEventListener(name, handler) {
      if (!listeners.has(name)) {
        listeners.set(name, new Set());
      }
      listeners.get(name).add(handler);
    },
    removeEventListener(name, handler) {
      listeners.get(name)?.delete(handler);
    },
    emit(name, event = {}) {
      for (const handler of [...(listeners.get(name) || [])]) {
        handler(event);
      }
    },
    listenerCount(name) {
      return listeners.get(name)?.size || 0;
    },
  };
}

function createFakeEnv({ isTop = true, hasFocus = true, visibilityState = "visible", activeTagName = "BODY", sendImpl } = {}) {
  const timers = createFakeTimers();
  const win = createFakeTarget();
  win.top = isTop ? win : {};
  const doc = createFakeTarget();
  const sent = [];
  const runtimeListeners = new Set();

  let focused = hasFocus;
  let vis = visibilityState;
  let tagName = activeTagName;

  doc.hasFocus = () => focused;
  Object.defineProperty(doc, "visibilityState", {
    get: () => vis,
  });
  Object.defineProperty(doc, "activeElement", {
    get: () => (tagName ? { tagName } : null),
  });

  const runtime = {
    lastError: null,
    sendMessage(msg) {
      sent.push(msg);
      if (sendImpl) {
        return sendImpl(msg);
      }
      return Promise.resolve();
    },
    onMessage: {
      addListener: (fn) => runtimeListeners.add(fn),
      removeListener: (fn) => runtimeListeners.delete(fn),
      dispatch(msg, sender = {}) {
        let response;
        for (const fn of runtimeListeners) {
          fn(msg, sender, (res) => {
            response = res;
          });
        }
        return response;
      },
    },
  };

  return {
    env: {
      window: win,
      document: doc,
      runtime,
      setTimeout: timers.setTimeout,
      clearTimeout: timers.clearTimeout,
      setInterval: timers.setInterval,
      clearInterval: timers.clearInterval,
    },
    win,
    doc,
    runtime,
    timers,
    sent,
    setFocused: (val) => {
      focused = val;
    },
    setVisibility: (val) => {
      vis = val;
    },
    setActiveTag: (val) => {
      tagName = val;
    },
  };
}

test("top frame unconditionally reports lifecycle events and clears baseline on pagehide", () => {
  const fixture = createFakeEnv({ isTop: true, hasFocus: true });
  const controller = createPageFocusController(fixture.env);
  assert.equal(controller.isTopFrame, true);

  controller.start();
  assert.deepEqual(fixture.sent, [{ type: "page_focus", page_focused: true }]);

  fixture.doc.emit("DOMContentLoaded");
  assert.equal(fixture.sent.length, 2);
  fixture.win.emit("pageshow");
  assert.equal(fixture.sent.length, 3);
  fixture.doc.emit("prerenderingchange");
  assert.equal(fixture.sent.length, 4);

  fixture.win.emit("focus");
  assert.equal(fixture.sent.length, 4, "dedups unchanged focus event");

  fixture.win.emit("pagehide");
  fixture.win.emit("focus");
  assert.equal(fixture.sent.length, 5, "re-reports after pagehide clears dedup baseline");

  assert.deepEqual(fixture.runtime.onMessage.dispatch({ type: "query_focus" }), {
    page_focused: true,
  });
  fixture.setFocused(false);
  assert.deepEqual(fixture.runtime.onMessage.dispatch({ type: "query_focus" }), {
    page_focused: false,
  });

  controller.dispose();
});

test("top frame re-checks document.hasFocus() after 0ms on blur and handles visibilitychange", () => {
  const fixture = createFakeEnv({ isTop: true, hasFocus: true });
  const controller = createPageFocusController(fixture.env);
  controller.start();
  fixture.sent.length = 0;

  fixture.win.emit("blur");
  assert.equal(fixture.sent.length, 0, "waits 0ms before reading hasFocus");
  fixture.timers.advanceBy(0);
  assert.equal(fixture.sent.length, 0, "stays silent if hasFocus is still true");

  fixture.win.emit("blur");
  fixture.setFocused(false);
  fixture.timers.advanceBy(0);
  assert.deepEqual(fixture.sent, [{ type: "page_focus", page_focused: false }]);

  fixture.setFocused(true);
  fixture.doc.emit("visibilitychange");
  assert.deepEqual(fixture.sent.at(-1), { type: "page_focus", page_focused: true });

  controller.dispose();
});

test("top frame runs 200ms poll only for active embedded frames and stops cleanly", () => {
  const fixture = createFakeEnv({
    isTop: true,
    hasFocus: true,
    visibilityState: "visible",
    activeTagName: "IFRAME",
  });
  const controller = createPageFocusController(fixture.env);
  controller.start();
  assert.equal(controller.isPollingEmbed(), true);

  fixture.timers.advanceBy(200);
  assert.equal(controller.isPollingEmbed(), true);
  assert.equal(fixture.sent.length, 1);

  fixture.setFocused(false);
  fixture.timers.advanceBy(200);
  assert.equal(controller.isPollingEmbed(), false);
  assert.deepEqual(fixture.sent.at(-1), { type: "page_focus", page_focused: false });

  fixture.setFocused(true);
  fixture.setActiveTag("OBJECT");
  fixture.win.emit("blur");
  fixture.timers.advanceBy(0);
  assert.equal(controller.isPollingEmbed(), true);

  fixture.setVisibility("hidden");
  fixture.doc.emit("visibilitychange");
  assert.equal(controller.isPollingEmbed(), false);

  fixture.setVisibility("visible");
  fixture.setActiveTag("EMBED");
  fixture.win.emit("pageshow");
  assert.equal(controller.isPollingEmbed(), true);

  fixture.win.emit("focus");
  assert.equal(controller.isPollingEmbed(), false);

  fixture.setActiveTag("FRAME");
  fixture.win.emit("blur");
  fixture.timers.advanceBy(0);
  assert.equal(controller.isPollingEmbed(), true);

  fixture.setActiveTag("DIV");
  fixture.timers.advanceBy(200);
  assert.equal(controller.isPollingEmbed(), false);

  controller.dispose();
  assert.equal(fixture.timers.activeCount(), 0);
});

test("child frame emits only frame_focus_hint on focus and blur", () => {
  const fixture = createFakeEnv({ isTop: false, hasFocus: false });
  const controller = createPageFocusController(fixture.env);
  assert.equal(controller.isTopFrame, false);

  controller.start();
  assert.deepEqual(fixture.sent, []);
  fixture.win.emit("focus");
  fixture.win.emit("blur");
  assert.deepEqual(fixture.sent, [
    { type: "frame_focus_hint" },
    { type: "frame_focus_hint" },
  ]);
  assert.equal(fixture.doc.listenerCount("DOMContentLoaded"), 0);

  controller.dispose();
});

test("swallows rejected or throwing runtime.sendMessage errors", async () => {
  const rejecting = createFakeEnv({
    isTop: true,
    sendImpl: () => Promise.reject(new Error("Extension context invalidated.")),
  });
  const c1 = createPageFocusController(rejecting.env);
  assert.doesNotThrow(() => c1.start());
  await Promise.resolve();
  c1.dispose();

  const throwing = createFakeEnv({
    isTop: true,
    sendImpl: () => {
      throw new Error("Disconnected port");
    },
  });
  const c2 = createPageFocusController(throwing.env);
  assert.doesNotThrow(() => c2.start());
  c2.dispose();
});
