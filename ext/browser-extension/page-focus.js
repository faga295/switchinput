(function initSwitchInputPageFocus(globalScope) {
  const EMBED_POLL_INTERVAL_MS = 200;
  const EMBED_TAG_NAMES = new Set(["IFRAME", "FRAME", "EMBED", "OBJECT"]);

  function defaultRuntime() {
    const api = globalScope.browser || globalScope.chrome;
    return api && api.runtime ? api.runtime : null;
  }

  function createPageFocusController(env) {
    const win = env.window;
    const doc = env.document;
    const runtime = env.runtime || null;
    const scheduleTimeout = env.setTimeout || ((fn, ms) => globalScope.setTimeout(fn, ms));
    const cancelTimeout = env.clearTimeout || ((id) => globalScope.clearTimeout(id));
    const scheduleInterval = env.setInterval || ((fn, ms) => globalScope.setInterval(fn, ms));
    const cancelInterval = env.clearInterval || ((id) => globalScope.clearInterval(id));

    const isTopFrame = win === win.top;
    let disposed = false;
    let lastReported;
    let blurTimer = null;
    let embedPollTimer = null;
    const cleanups = [];

    function addListener(target, eventName, handler) {
      if (!target || typeof target.addEventListener !== "function") {
        return;
      }
      target.addEventListener(eventName, handler, false);
      cleanups.push(() => {
        if (typeof target.removeEventListener === "function") {
          target.removeEventListener(eventName, handler, false);
        }
      });
    }

    function safeSendMessage(payload) {
      if (disposed || !runtime || typeof runtime.sendMessage !== "function") {
        return;
      }
      try {
        const result = runtime.sendMessage(payload);
        if (result && typeof result.then === "function") {
          result.catch(() => {});
        } else {
          void runtime.lastError;
        }
      } catch {
        // Ignore benign disconnected extension runtime errors.
      }
    }

    function currentHasFocus() {
      try {
        return Boolean(doc && typeof doc.hasFocus === "function" && doc.hasFocus());
      } catch {
        return false;
      }
    }

    function isHidden() {
      return doc && doc.visibilityState === "hidden";
    }

    function isEmbeddedFrameActive() {
      const tagName = doc && doc.activeElement && doc.activeElement.tagName;
      if (typeof tagName !== "string") {
        return false;
      }
      return EMBED_TAG_NAMES.has(tagName.toUpperCase());
    }

    function clearBlurTimer() {
      if (blurTimer !== null) {
        cancelTimeout(blurTimer);
        blurTimer = null;
      }
    }

    function stopEmbedPoll() {
      if (embedPollTimer !== null) {
        cancelInterval(embedPollTimer);
        embedPollTimer = null;
      }
    }

    function reportFocus(force) {
      const focused = currentHasFocus();
      if (!force && lastReported === focused) {
        return;
      }
      lastReported = focused;
      safeSendMessage({ type: "page_focus", page_focused: focused });
    }

    function shouldPollEmbeddedFrame() {
      return !disposed && currentHasFocus() && !isHidden() && isEmbeddedFrameActive();
    }

    function syncEmbedPoll() {
      if (shouldPollEmbeddedFrame()) {
        if (embedPollTimer === null) {
          embedPollTimer = scheduleInterval(() => {
            if (disposed) {
              stopEmbedPoll();
              return;
            }
            const focused = currentHasFocus();
            if (!focused) {
              stopEmbedPoll();
              reportFocus(false);
              return;
            }
            if (isHidden() || !isEmbeddedFrameActive()) {
              stopEmbedPoll();
            }
          }, EMBED_POLL_INTERVAL_MS);
        }
      } else {
        stopEmbedPoll();
      }
    }

    function start() {
      if (disposed) {
        return;
      }
      if (!isTopFrame) {
        addListener(win, "focus", () => {
          safeSendMessage({ type: "frame_focus_hint" });
        });
        addListener(win, "blur", () => {
          safeSendMessage({ type: "frame_focus_hint" });
        });
        return;
      }

      if (runtime && runtime.onMessage && typeof runtime.onMessage.addListener === "function") {
        const onMessage = (message, _sender, sendResponse) => {
          if (message && message.type === "query_focus" && typeof sendResponse === "function") {
            sendResponse({ page_focused: currentHasFocus() });
          }
        };
        runtime.onMessage.addListener(onMessage);
        cleanups.push(() => {
          if (typeof runtime.onMessage.removeListener === "function") {
            runtime.onMessage.removeListener(onMessage);
          }
        });
      }

      const handleUnconditional = () => {
        clearBlurTimer();
        reportFocus(true);
        syncEmbedPoll();
      };

      addListener(doc, "DOMContentLoaded", handleUnconditional);
      addListener(win, "pageshow", handleUnconditional);
      addListener(doc, "prerenderingchange", handleUnconditional);

      addListener(win, "pagehide", () => {
        clearBlurTimer();
        stopEmbedPoll();
        lastReported = undefined;
      });

      addListener(win, "focus", () => {
        clearBlurTimer();
        stopEmbedPoll();
        reportFocus(false);
      });

      addListener(win, "blur", () => {
        clearBlurTimer();
        blurTimer = scheduleTimeout(() => {
          blurTimer = null;
          if (disposed) {
            return;
          }
          reportFocus(false);
          syncEmbedPoll();
        }, 0);
      });

      addListener(doc, "visibilitychange", () => {
        if (isHidden()) {
          stopEmbedPoll();
        } else {
          syncEmbedPoll();
        }
        reportFocus(false);
      });

      handleUnconditional();
    }

    function dispose() {
      if (disposed) {
        return;
      }
      disposed = true;
      clearBlurTimer();
      stopEmbedPoll();
      while (cleanups.length > 0) {
        const cleanup = cleanups.pop();
        cleanup();
      }
    }

    return {
      start,
      dispose,
      isTopFrame,
      isPollingEmbed: () => embedPollTimer !== null,
    };
  }

  globalScope.__switchinputPageFocus = { createPageFocusController };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = { createPageFocusController };
  }

  if (
    typeof window !== "undefined" &&
    typeof document !== "undefined" &&
    !globalScope.__SWITCHINPUT_DISABLE_AUTO_INIT__
  ) {
    const controller = createPageFocusController({
      window,
      document,
      runtime: defaultRuntime(),
    });
    controller.start();
  }
})(globalThis);
