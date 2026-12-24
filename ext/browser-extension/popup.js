import { extractHostFromTab } from "./domain.js";
import {
  badgeGlyph,
  chromiumFaviconUrl,
  createPopupController,
  inputTileState,
} from "./popup-core.js";

const rawApi = globalThis.browser ?? globalThis.chrome;

function callApiAsync(target, methodName, ...args) {
  const fn = target && target[methodName];
  if (typeof fn !== "function") {
    return Promise.reject(new Error(`Missing WebExtension API: ${methodName}`));
  }
  return new Promise((resolve, reject) => {
    try {
      const maybePromise = fn.call(target, ...args);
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
        fn.call(target, ...args, (result) => {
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

function hasFaviconPermission() {
  const manifest =
    typeof rawApi?.runtime?.getManifest === "function"
      ? rawApi.runtime.getManifest()
      : null;
  return Array.isArray(manifest?.permissions) && manifest.permissions.includes("favicon");
}

function getRuntimeUrl(path) {
  if (typeof rawApi?.runtime?.getURL !== "function") {
    return null;
  }
  return rawApi.runtime.getURL(path);
}

function isLocalDataImageUri(uri) {
  return typeof uri === "string" && /^data:image\/[a-z0-9.+-]+[,;]/i.test(uri) && !/["'()\\\r\n]/.test(uri);
}

function resolveDisplayIconUrl(row, state) {
  if (isLocalDataImageUri(row.icon_uri)) {
    return row.icon_uri;
  }
  if (row.is_active && isLocalDataImageUri(state.activeTabFavIconUrl)) {
    return state.activeTabFavIconUrl;
  }
  if (hasFaviconPermission()) {
    return chromiumFaviconUrl(
      getRuntimeUrl,
      row.name,
      row.is_active ? state.activeTabUrl : null
    );
  }
  return null;
}

function resolveLocalCacheSourceUrl(host, tabFavIconUrl, tabUrl) {
  if (isLocalDataImageUri(tabFavIconUrl)) {
    return tabFavIconUrl;
  }
  if (hasFaviconPermission()) {
    return chromiumFaviconUrl(getRuntimeUrl, host, tabUrl);
  }
  return null;
}

function blobToBase64(blob) {
  return new Promise((resolve) => {
    const reader = new FileReader();
    reader.onloadend = () => {
      const result = reader.result;
      if (typeof result !== "string") {
        resolve(null);
        return;
      }
      const commaIndex = result.indexOf(",");
      resolve(commaIndex >= 0 ? result.slice(commaIndex + 1) : null);
    };
    reader.onerror = () => resolve(null);
    reader.readAsDataURL(blob);
  });
}

function loadImageElement(src) {
  return new Promise((resolve) => {
    if (typeof Image !== "function") {
      resolve(null);
      return;
    }
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => resolve(null);
    img.src = src;
  });
}

async function extractLocalIconBase64(host, tabFavIconUrl, tabUrl) {
  const src = resolveLocalCacheSourceUrl(host, tabFavIconUrl, tabUrl);
  if (!src) {
    return null;
  }
  const img = await loadImageElement(src);
  if (!img || !img.naturalWidth || !img.naturalHeight) {
    return null;
  }
  const size = 32;
  try {
    if (typeof OffscreenCanvas === "function") {
      const canvas = new OffscreenCanvas(size, size);
      const ctx = canvas.getContext("2d");
      if (!ctx) {
        return null;
      }
      ctx.clearRect(0, 0, size, size);
      ctx.drawImage(img, 0, 0, size, size);
      const blob = await canvas.convertToBlob({ type: "image/png" });
      return await blobToBase64(blob);
    }
    if (typeof document !== "undefined" && typeof document.createElement === "function") {
      const canvas = document.createElement("canvas");
      canvas.width = size;
      canvas.height = size;
      const ctx = canvas.getContext("2d");
      if (!ctx) {
        return null;
      }
      ctx.clearRect(0, 0, size, size);
      ctx.drawImage(img, 0, 0, size, size);
      const dataUrl = canvas.toDataURL("image/png");
      const commaIndex = dataUrl.indexOf(",");
      return commaIndex >= 0 ? dataUrl.slice(commaIndex + 1) : null;
    }
  } catch {
    return null;
  }
  return null;
}

async function getActiveTab() {
  if (!rawApi?.tabs || typeof rawApi.tabs.query !== "function") {
    return null;
  }
  try {
    const tabs = await callApiAsync(rawApi.tabs, "query", {
      active: true,
      currentWindow: true,
    });
    const tab = Array.isArray(tabs) ? tabs[0] : null;
    if (!tab || tab.incognito) {
      return null;
    }
    const host = extractHostFromTab(tab);
    if (!host) {
      return null;
    }
    const rawUrl = tab.pendingUrl || tab.url;
    return {
      host,
      url: typeof rawUrl === "string" ? rawUrl : null,
      favIconUrl: typeof tab.favIconUrl === "string" ? tab.favIconUrl : null,
    };
  } catch {
    return null;
  }
}

async function sendPopupRpc(rpc, params) {
  if (!rawApi?.runtime || typeof rawApi.runtime.sendMessage !== "function") {
    return { ok: false, error: "SwitchInput is not running" };
  }
  try {
    const res = await callApiAsync(rawApi.runtime, "sendMessage", {
      type: "popup_rpc",
      rpc,
      params,
    });
    if (res && typeof res === "object") {
      return res;
    }
    return { ok: false, error: "SwitchInput is not running" };
  } catch (error) {
    return {
      ok: false,
      error: String(error?.message || error || "SwitchInput is not running"),
    };
  }
}

function createSvgIcon(kind) {
  const svgNs = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(svgNs, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "1.9");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");

  const append = (tag, attrs) => {
    const el = document.createElementNS(svgNs, tag);
    for (const [key, value] of Object.entries(attrs)) {
      el.setAttribute(key, value);
    }
    svg.appendChild(el);
  };

  if (kind === "globe") {
    append("circle", { cx: "12", cy: "12", r: "9" });
    append("path", { d: "M3.6 9h16.8" });
    append("path", { d: "M3.6 15h16.8" });
    append("path", { d: "M12 3a14 14 0 0 1 0 18" });
    append("path", { d: "M12 3a14 14 0 0 0 0 18" });
  } else if (kind === "search") {
    append("circle", { cx: "11", cy: "11", r: "8" });
    append("path", { d: "m21 21-4.3-4.3" });
  } else {
    append("circle", { cx: "12", cy: "12", r: "9" });
    append("path", { d: "M12 8v4" });
    append("path", { d: "M12 16h.01" });
  }
  return svg;
}

function createFallbackBadge(host) {
  const fallback = document.createElement("span");
  fallback.className = "site-icon-fallback";
  const match = typeof host === "string" ? host.match(/[a-z0-9]/i) : null;
  if (match) {
    fallback.textContent = match[0].toUpperCase();
  } else {
    fallback.appendChild(createSvgIcon("globe"));
  }
  return fallback;
}

function createSiteIconElement(row, state) {
  const wrapper = document.createElement("div");
  wrapper.className = "site-icon";

  const iconUrl = resolveDisplayIconUrl(row, state);
  if (!iconUrl) {
    wrapper.appendChild(createFallbackBadge(row.name));
    return wrapper;
  }

  const img = document.createElement("img");
  img.alt = "";
  img.decoding = "async";
  img.referrerPolicy = "no-referrer";
  img.addEventListener("error", () => {
    wrapper.replaceChildren(createFallbackBadge(row.name));
  });
  img.src = iconUrl;
  wrapper.appendChild(img);
  return wrapper;
}

const searchInput = document.getElementById("search-input");
const clearSearchBtn = document.getElementById("clear-search-btn");
const applyBtn = document.getElementById("apply-btn");
const inlineError = document.getElementById("inline-error");
const siteList = document.getElementById("site-list");
const statePanel = document.getElementById("state-panel");

function renderStatePanel({ spinner = false, iconKind = "alert", title, description, showRetry = false }) {
  statePanel.replaceChildren();
  if (spinner) {
    const spin = document.createElement("div");
    spin.className = "spinner";
    statePanel.appendChild(spin);
  } else {
    const iconWrap = document.createElement("div");
    iconWrap.className = "state-icon";
    iconWrap.appendChild(createSvgIcon(iconKind));
    statePanel.appendChild(iconWrap);
  }

  const titleEl = document.createElement("p");
  titleEl.className = "state-title";
  titleEl.textContent = title;
  statePanel.appendChild(titleEl);

  if (description) {
    const descEl = document.createElement("p");
    descEl.className = "state-desc";
    descEl.textContent = description;
    statePanel.appendChild(descEl);
  }

  if (showRetry) {
    const retryBtn = document.createElement("button");
    retryBtn.type = "button";
    retryBtn.className = "retry-btn";
    retryBtn.textContent = "Retry";
    retryBtn.addEventListener("click", () => {
      void controller.retry();
    });
    statePanel.appendChild(retryBtn);
  }

  siteList.hidden = true;
  statePanel.hidden = false;
}

function renderRow(row, sources, state) {
  const rowEl = document.createElement("div");
  rowEl.className = "site-row";
  rowEl.setAttribute("role", "listitem");

  const infoEl = document.createElement("div");
  infoEl.className = "site-info";
  infoEl.appendChild(createSiteIconElement(row, state));

  const textEl = document.createElement("div");
  textEl.className = "site-text";

  const titleLine = document.createElement("div");
  titleLine.className = "site-title-line";

  const nameEl = document.createElement("span");
  nameEl.className = "site-name";
  nameEl.textContent = row.name;
  nameEl.title = row.name;
  titleLine.appendChild(nameEl);

  if (row.is_active) {
    const dotEl = document.createElement("span");
    dotEl.className = "active-dot";
    dotEl.setAttribute("aria-label", "Current tab");
    titleLine.appendChild(dotEl);
  }
  textEl.appendChild(titleLine);

  if (!row.configured_input_id && row.inherited_from) {
    const subEl = document.createElement("span");
    subEl.className = "site-subtitle";
    subEl.textContent = `Inherits ${row.inherited_from}`;
    textEl.appendChild(subEl);
  }

  infoEl.appendChild(textEl);
  rowEl.appendChild(infoEl);

  const tileGroup = document.createElement("div");
  tileGroup.className = "tile-group";

  for (const source of sources) {
    const tileState = inputTileState(row, source);
    const stateLabel =
      tileState === "selected"
        ? "Configured"
        : tileState === "recommended"
          ? "Frequent"
          : "Unset";
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "tile-btn";
    btn.dataset.state = tileState;
    btn.disabled = state.busy;
    btn.setAttribute("aria-pressed", tileState === "selected" ? "true" : "false");
    btn.setAttribute("aria-label", `${row.name} · ${source.name} (${stateLabel})`);
    btn.title = source.name;
    btn.addEventListener("click", () => {
      void controller.toggleSource(row.name, source.id);
    });

    if (isLocalDataImageUri(source.icon_uri)) {
      const iconEl = document.createElement("span");
      iconEl.className = "tile-icon";
      iconEl.style.webkitMaskImage = `url("${source.icon_uri}")`;
      iconEl.style.maskImage = `url("${source.icon_uri}")`;
      btn.appendChild(iconEl);
    } else {
      const glyph = badgeGlyph(source.id, source.short_label);
      const badge = document.createElement("span");
      badge.className = [...glyph].length === 1 ? "tile-badge single-char" : "tile-badge";
      badge.textContent = glyph;
      btn.appendChild(badge);
    }
    tileGroup.appendChild(btn);
  }

  rowEl.appendChild(tileGroup);
  return rowEl;
}

function render(state) {
  clearSearchBtn.hidden = state.query.length === 0;
  const recommendCount = state.snapshot?.pending_site_recommend_count ?? 0;
  if (state.status === "ready" && recommendCount > 0) {
    applyBtn.hidden = false;
    applyBtn.disabled = state.busy;
    applyBtn.textContent = `Apply (${recommendCount})`;
  } else {
    applyBtn.hidden = true;
  }

  if (state.status === "ready" && state.error) {
    inlineError.hidden = false;
    inlineError.textContent = state.error;
  } else {
    inlineError.hidden = true;
    inlineError.textContent = "";
  }

  if (state.status === "loading") {
    renderStatePanel({
      spinner: true,
      title: "Connecting…",
    });
    return;
  }

  if (state.status === "error") {
    renderStatePanel({
      iconKind: "alert",
      title: "SwitchInput is not running",
      description:
        state.error && state.error !== "SwitchInput is not running"
          ? state.error
          : "Open SwitchInput Desktop to manage website input sources.",
      showRetry: true,
    });
    return;
  }

  const rows = state.rows;
  if (rows.length === 0) {
    const hasQuery = state.query.trim().length > 0;
    renderStatePanel({
      iconKind: hasQuery ? "search" : "globe",
      title: hasQuery ? "No matching sites" : "No sites yet",
      description: hasQuery
        ? "Try a different keyword or clear the search."
        : "Visit a website to configure its input source.",
    });
    return;
  }

  const sources = state.snapshot?.input_sources ?? [];
  const fragment = document.createDocumentFragment();
  for (const row of rows) {
    fragment.appendChild(renderRow(row, sources, state));
  }
  siteList.replaceChildren(fragment);
  statePanel.hidden = true;
  siteList.hidden = false;
}

const controller = createPopupController({
  rpc: sendPopupRpc,
  getActiveTab,
  extractLocalIconBase64,
  onChange: render,
});

searchInput.addEventListener("input", () => {
  controller.setQuery(searchInput.value);
});

clearSearchBtn.addEventListener("click", () => {
  searchInput.value = "";
  controller.setQuery("");
  searchInput.focus();
});

applyBtn.addEventListener("click", () => {
  void controller.applyRecommended();
});

void controller.load();
